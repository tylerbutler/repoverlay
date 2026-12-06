//! Cache management for GitHub repository overlays and configured sources.
//!
//! Handles downloading, caching, and updating GitHub repositories for use as overlays.

use anyhow::{Context, Result, bail};
use directories::ProjectDirs;
use jiff::Timestamp;
use log::{debug, trace, warn};
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::github::{GitHubSource, GitRef};
use crate::path_safety::validate_path_component;

/// Execute a git command in a directory and return the output.
fn git_in_dir(repo_path: &Path, args: &[&str]) -> Result<Output> {
    trace!("git {} in {}", args.join(" "), repo_path.display()); // args.join() not inlinable
    Command::new("git")
        .args(args)
        .current_dir(repo_path)
        .output()
        .with_context(|| format!("Failed to execute git {}", args.first().unwrap_or(&""))) // unwrap_or not inlinable
}

/// Execute a git command in a directory and check for success.
fn git_run(repo_path: &Path, args: &[&str]) -> Result<()> {
    let output = git_in_dir(repo_path, args)?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let cmd = args.first().unwrap_or(&"");
        let msg = stderr.trim();
        bail!("git {cmd} failed: {msg}")
    }
}

/// Metadata about a cached repository.
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct CacheMeta {
    /// The clone URL
    pub(crate) clone_url: String,
    /// When the cache was last fetched
    pub(crate) last_fetched: Timestamp,
    /// The git ref that was requested
    pub(crate) requested_ref: String,
    /// The resolved commit SHA
    pub(crate) commit: String,
}

/// Result of caching a GitHub repository.
#[derive(Debug)]
pub(crate) struct CachedOverlay {
    /// Path to the overlay files (may include subpath)
    pub(crate) path: PathBuf,
    /// The resolved commit SHA
    pub(crate) commit: String,
    /// When the cache was created/updated
    #[allow(dead_code)]
    pub(crate) cached_at: Timestamp,
}

/// Information about a cached repository.
#[derive(Debug)]
pub(crate) struct CachedRepoInfo {
    /// Owner name
    pub(crate) owner: String,
    /// Repository name
    pub(crate) repo: String,
    /// Path to the cached repo
    pub(crate) path: PathBuf,
    /// Cache metadata (if available)
    pub(crate) meta: Option<CacheMeta>,
}

/// Information about a cached configured source.
#[derive(Debug)]
pub(crate) struct CachedSourceInfo {
    /// Source name.
    #[allow(dead_code)] // Consumed by the next cache CLI task.
    pub(crate) name: String,
    /// Path to the cached source.
    #[allow(dead_code)] // Consumed by the next cache CLI task.
    pub(crate) path: PathBuf,
}

/// Counts returned when clearing cache namespaces.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CacheClearCounts {
    /// Number of cached GitHub repositories removed.
    pub(crate) github: usize,
    /// Number of cached configured sources removed.
    #[allow(dead_code)] // Reported once the cache CLI displays both namespace counts.
    pub(crate) sources: usize,
}

/// Manager for the overlay cache.
#[derive(Debug, Clone)]
pub(crate) struct CacheManager {
    cache_dir: PathBuf,
}

/// Parse and validate a cache directory override.
pub(crate) fn parse_cache_dir_override(value: Option<&OsStr>) -> Result<Option<PathBuf>> {
    let Some(value) = value else {
        return Ok(None);
    };

    if value.is_empty() {
        bail!("REPOVERLAY_CACHE_DIR cannot be empty");
    }

    let path = Path::new(value);
    if !path.is_absolute() {
        bail!("REPOVERLAY_CACHE_DIR must be an absolute path");
    }

    Ok(Some(path.to_path_buf()))
}

/// Get the default cache directory from platform conventions.
pub(crate) fn default_cache_dir() -> Result<PathBuf> {
    let proj_dirs = ProjectDirs::from("", "", "repoverlay")
        .ok_or_else(|| anyhow::anyhow!("Could not determine cache directory"))?;

    Ok(proj_dirs.cache_dir().to_path_buf())
}

/// Get the cache directory.
pub(crate) fn cache_dir() -> Result<PathBuf> {
    if let Some(dir) =
        parse_cache_dir_override(std::env::var_os("REPOVERLAY_CACHE_DIR").as_deref())?
    {
        return Ok(dir);
    }

    default_cache_dir()
}

/// Build a configured-source cache path beneath a cache root.
pub(crate) fn configured_source_cache_path(cache_root: &Path, name: &str) -> Result<PathBuf> {
    validate_path_component(name)?;
    Ok(cache_root.join("sources").join(name))
}

#[allow(clippy::unused_self)]
impl CacheManager {
    /// Create a new cache manager.
    pub(crate) fn new() -> Result<Self> {
        let cache_dir = cache_dir()?;
        Ok(Self { cache_dir })
    }

    /// Get the cache directory path.
    pub(crate) fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// Ensure a GitHub repository is cached and at the correct ref.
    ///
    /// Returns the path to the overlay files.
    pub(crate) fn ensure_cached(
        &self,
        source: &GitHubSource,
        update: bool,
    ) -> Result<CachedOverlay> {
        let repo_path = self.repo_path(source)?;
        let owner = &source.owner;
        let repo = &source.repo;
        let git_ref = source.git_ref.as_str();
        debug!("ensure_cached: {owner}/{repo} at {git_ref} (update={update})");

        let path = repo_path.display();
        if repo_path.exists() {
            debug!("cache hit: {path}");
            if update {
                self.update_repo(&repo_path)?;
            }
            self.checkout_ref(&repo_path, source)?;
        } else {
            debug!("cache miss, cloning to {path}");
            self.clone_repo(source, &repo_path)?;
        }

        let overlay_path = match &source.subpath {
            Some(subpath) => {
                let path = repo_path.join(subpath);
                if !path.exists() {
                    let subpath_display = subpath.display();
                    let owner = &source.owner;
                    let repo = &source.repo;
                    bail!("Subpath '{subpath_display}' not found in repository {owner}/{repo}");
                }
                path
            }
            None => repo_path.clone(),
        };

        let commit = self.get_current_commit(&repo_path)?;
        let cached_at = Timestamp::now();

        // Save cache metadata
        self.save_meta(&repo_path, source, &commit)?;

        Ok(CachedOverlay {
            path: overlay_path,
            commit,
            cached_at,
        })
    }

    /// Get the path where a repository would be cached.
    pub(crate) fn repo_path(&self, source: &GitHubSource) -> Result<PathBuf> {
        self.github_cache_path(&source.owner, &source.repo)
    }

    /// Get the path where a configured source would be cached.
    fn source_path(&self, name: &str) -> Result<PathBuf> {
        configured_source_cache_path(&self.cache_dir, name)
    }

    fn github_cache_path(&self, owner: &str, repo: &str) -> Result<PathBuf> {
        validate_path_component(owner)?;
        validate_path_component(repo)?;
        Ok(self.cache_dir.join("github").join(owner).join(repo))
    }

    /// Clone a repository.
    fn clone_repo(&self, source: &GitHubSource, target: &Path) -> Result<()> {
        let owner = &source.owner;
        let repo = &source.repo;
        let target_display = target.display();
        debug!("cloning {owner}/{repo} to {target_display}");

        // Create parent directories
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut cmd = Command::new("git");
        cmd.args(["clone", "--depth", "1"]);

        // If specific branch/tag, clone that
        match &source.git_ref {
            GitRef::Branch(branch) | GitRef::Tag(branch) => {
                cmd.args(["--branch", branch]);
            }
            GitRef::Default | GitRef::Commit(_) => {
                // Clone default branch, will checkout specific commit after
            }
        }

        cmd.arg("--");
        cmd.arg(source.clone_url());
        cmd.arg(target);

        let output = cmd.output().context("Failed to execute git clone")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let owner = &source.owner;
            let repo = &source.repo;
            if stderr.contains("not found") || stderr.contains("Repository not found") {
                bail!("Repository not found: {owner}/{repo}");
            }
            if stderr.contains("could not find remote branch") {
                let git_ref = source.git_ref.as_str();
                bail!("Branch or tag not found: {git_ref} in {owner}/{repo}");
            }
            let msg = stderr.trim();
            bail!("Failed to clone repository: {msg}");
        }

        // If a specific commit was requested, we need to fetch and checkout
        if let GitRef::Commit(sha) = &source.git_ref {
            self.fetch_commit(target, sha)?;
        }

        Ok(())
    }

    /// Update an existing cached repository.
    fn update_repo(&self, repo_path: &Path) -> Result<()> {
        let path = repo_path.display();
        debug!("fetching updates for {path}");
        git_run(repo_path, &["fetch", "--depth", "1", "origin"]).context("Failed to fetch updates")
    }

    /// Checkout a specific ref.
    fn checkout_ref(&self, repo_path: &Path, source: &GitHubSource) -> Result<()> {
        let git_ref = source.git_ref.as_str();
        debug!("checkout_ref: {git_ref}");
        let ref_spec = match &source.git_ref {
            GitRef::Default => "origin/HEAD",
            GitRef::Branch(b) => {
                // For branches, try origin/branch first
                let origin_ref = format!("origin/{b}");
                if self.ref_exists(repo_path, &origin_ref)? {
                    debug!("using remote ref: {origin_ref}");
                    return self.do_checkout(repo_path, &origin_ref);
                }
                // Fall back to local ref
                debug!("remote ref not found, falling back to local: {b}");
                b.as_str()
            }
            GitRef::Tag(t) => t.as_str(),
            GitRef::Commit(c) => c.as_str(),
        };

        self.do_checkout(repo_path, ref_spec)
    }

    /// Check if a ref exists in the repository.
    fn ref_exists(&self, repo_path: &Path, ref_spec: &str) -> Result<bool> {
        let output = git_in_dir(repo_path, &["rev-parse", "--verify", ref_spec])?;
        Ok(output.status.success())
    }

    /// Perform the actual checkout.
    ///
    /// The trailing `--` marks the ref as a revision, not a pathspec, so a ref
    /// that also names a file in the worktree cannot be misinterpreted.
    fn do_checkout(&self, repo_path: &Path, ref_spec: &str) -> Result<()> {
        git_run(repo_path, &["checkout", ref_spec, "--"])
            .with_context(|| format!("Failed to checkout {ref_spec}"))
    }

    /// Fetch a specific commit.
    fn fetch_commit(&self, repo_path: &Path, sha: &str) -> Result<()> {
        // First, unshallow if needed to access the commit (ignore errors - might already be complete)
        let _ = git_in_dir(repo_path, &["fetch", "--unshallow", "origin", "--"]);

        // Fetch the specific commit
        let short_sha = &sha[..12.min(sha.len())];
        git_run(repo_path, &["fetch", "origin", sha, "--"])
            .with_context(|| format!("Failed to fetch commit {short_sha}"))?;

        // Checkout the commit
        git_run(repo_path, &["checkout", sha, "--"])
            .with_context(|| format!("Failed to checkout commit {short_sha}"))
    }

    /// Get the current commit SHA.
    fn get_current_commit(&self, repo_path: &Path) -> Result<String> {
        let output = git_in_dir(repo_path, &["rev-parse", "HEAD"])?;
        if !output.status.success() {
            bail!("Failed to get current commit");
        }
        Ok(String::from_utf8(output.stdout)?.trim().to_string())
    }

    /// Save cache metadata.
    fn save_meta(&self, repo_path: &Path, source: &GitHubSource, commit: &str) -> Result<()> {
        let meta = CacheMeta {
            clone_url: source.clone_url(),
            last_fetched: Timestamp::now(),
            requested_ref: source.git_ref.as_str().to_string(),
            commit: commit.to_string(),
        };

        let meta_path = repo_path.join(".repoverlay-cache-meta.ccl");
        fs::write(&meta_path, sickle::to_string(&meta)?)?;

        Ok(())
    }

    /// Load cache metadata.
    fn load_meta(&self, repo_path: &Path) -> Option<CacheMeta> {
        let meta_path = repo_path.join(".repoverlay-cache-meta.ccl");
        if meta_path.exists() {
            match fs::read_to_string(&meta_path) {
                Ok(content) => match sickle::from_str(&content) {
                    Ok(meta) => return Some(meta),
                    Err(e) => {
                        let path = meta_path.display();
                        warn!("failed to parse cache meta {path}: {e}");
                    }
                },
                Err(e) => {
                    let path = meta_path.display();
                    warn!("failed to read cache meta {path}: {e}");
                }
            }
        }
        None
    }

    fn remove_path(path: &Path) -> Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_dir() => {
                fs::remove_dir_all(path)?;
                Ok(true)
            }
            Ok(_) => {
                fs::remove_file(path)?;
                Ok(true)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    fn require_real_directory(path: &Path, label: &str) -> Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_dir() => Ok(true),
            Ok(_) => bail!("{label} is not a directory"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    fn prune_empty_dir(path: &Path) -> Result<()> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err.into()),
        };

        if metadata.is_dir() && path.read_dir()?.next().is_none() {
            fs::remove_dir(path)?;
        }

        Ok(())
    }

    /// List all cached repositories.
    pub(crate) fn list_cached(&self) -> Result<Vec<CachedRepoInfo>> {
        let github_dir = self.cache_dir.join("github");

        if !github_dir.is_dir() {
            return Ok(Vec::new());
        }

        let mut repos = Vec::new();

        for owner_entry in fs::read_dir(&github_dir)? {
            let owner_entry = owner_entry?;
            if !owner_entry.file_type()?.is_dir() {
                continue;
            }

            let owner = owner_entry.file_name().to_string_lossy().to_string();

            for repo_entry in fs::read_dir(owner_entry.path())? {
                let repo_entry = repo_entry?;
                if !repo_entry.file_type()?.is_dir() {
                    continue;
                }

                let repo = repo_entry.file_name().to_string_lossy().to_string();
                let path = repo_entry.path();
                let meta = self.load_meta(&path);

                repos.push(CachedRepoInfo {
                    owner: owner.clone(),
                    repo,
                    path,
                    meta,
                });
            }
        }

        repos.sort_by(|a, b| (&a.owner, &a.repo).cmp(&(&b.owner, &b.repo)));

        Ok(repos)
    }

    /// List all cached configured sources.
    pub(crate) fn list_cached_sources(&self) -> Result<Vec<CachedSourceInfo>> {
        let sources_dir = self.cache_dir.join("sources");

        if !sources_dir.is_dir() {
            return Ok(Vec::new());
        }

        let mut sources = Vec::new();

        for source_entry in fs::read_dir(&sources_dir)? {
            let source_entry = source_entry?;
            if !source_entry.file_type()?.is_dir() {
                continue;
            }

            sources.push(CachedSourceInfo {
                name: source_entry.file_name().to_string_lossy().to_string(),
                path: source_entry.path(),
            });
        }

        sources.sort_by(|a, b| a.name.cmp(&b.name));

        Ok(sources)
    }

    /// Remove a specific cached repository.
    pub(crate) fn remove_cached(&self, owner: &str, repo: &str) -> Result<bool> {
        validate_path_component(owner)?;
        validate_path_component(repo)?;

        if !Self::require_real_directory(&self.cache_dir, "cache root")? {
            return Ok(false);
        }

        let github_dir = self.cache_dir.join("github");
        if !Self::require_real_directory(&github_dir, "cache github namespace")? {
            return Ok(false);
        }

        let owner_dir = github_dir.join(owner);
        if !Self::require_real_directory(&owner_dir, "cache github owner")? {
            return Ok(false);
        }

        let path = owner_dir.join(repo);

        if !Self::remove_path(&path)? {
            return Ok(false);
        }

        // Clean up empty parent directories.
        Self::prune_empty_dir(&owner_dir)?;

        Ok(true)
    }

    /// Remove a specific cached configured source.
    pub(crate) fn remove_cached_source(&self, name: &str) -> Result<bool> {
        validate_path_component(name)?;

        if !Self::require_real_directory(&self.cache_dir, "cache root")? {
            return Ok(false);
        }

        let sources_dir = self.cache_dir.join("sources");
        if !Self::require_real_directory(&sources_dir, "cache sources namespace")? {
            return Ok(false);
        }

        let path = self.source_path(name)?;

        if !Self::remove_path(&path)? {
            return Ok(false);
        }

        // Clean up empty parent directories.
        let sources_dir = self.cache_dir.join("sources");
        Self::prune_empty_dir(&sources_dir)?;

        Ok(true)
    }

    /// Clear the entire cache.
    pub(crate) fn clear_cache(&self) -> Result<CacheClearCounts> {
        if !Self::require_real_directory(&self.cache_dir, "cache root")? {
            return Ok(CacheClearCounts::default());
        }

        let counts = CacheClearCounts {
            github: self.list_cached()?.len(),
            sources: self.list_cached_sources()?.len(),
        };

        let github_dir = self.cache_dir.join("github");
        let sources_dir = self.cache_dir.join("sources");

        Self::remove_path(&github_dir)?;
        Self::remove_path(&sources_dir)?;

        Ok(counts)
    }

    /// Check for updates to a cached repository.
    ///
    /// Returns the latest commit on the default branch if different from current.
    pub(crate) fn check_for_updates(&self, source: &GitHubSource) -> Result<Option<String>> {
        let repo_path = self.repo_path(source)?;

        if !repo_path.exists() {
            return Ok(None);
        }

        let current_commit = match self.get_current_commit(&repo_path) {
            Ok(commit) => commit,
            Err(err) => {
                warn!("could not determine current commit for cached repo: {err}");
                return Ok(None);
            }
        };

        // Fetch latest
        let output = git_in_dir(&repo_path, &["fetch", "--depth", "1", "origin"])?;
        if !output.status.success() {
            return Ok(None);
        }

        // Get the remote HEAD commit
        let ref_spec = match &source.git_ref {
            GitRef::Default => "origin/HEAD".to_string(),
            GitRef::Branch(b) => format!("origin/{b}"),
            GitRef::Tag(_) | GitRef::Commit(_) => {
                // Tags and commits don't have "updates"
                return Ok(None);
            }
        };

        let output = git_in_dir(&repo_path, &["rev-parse", &ref_spec])?;
        if !output.status.success() {
            return Ok(None);
        }

        let remote_commit = String::from_utf8(output.stdout)?.trim().to_string();

        if remote_commit == current_commit {
            Ok(None)
        } else {
            Ok(Some(remote_commit))
        }
    }
}

/// Get the cache directory.
#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[cfg(unix)]
    use std::os::unix::fs as unix_fs;

    /// Run a git command in `repo`, asserting success.
    fn git_ok(repo: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("failed to run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn checkout_ref_succeeds_when_branch_name_matches_a_file_path() {
        // A ref that is simultaneously a valid pathspec must not be
        // misinterpreted by git; checkout invocations disambiguate with `--`.
        let temp = TempDir::new().unwrap();
        let repo = temp.path();
        git_ok(repo, &["init", "--initial-branch=main"]);
        fs::write(repo.join("dual"), "content").unwrap();
        git_ok(repo, &["add", "dual"]);
        git_ok(
            repo,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
        );
        // Branch name shadows the committed file path.
        git_ok(repo, &["branch", "dual"]);

        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };
        let source = GitHubSource {
            owner: "owner".to_string(),
            repo: "repo".to_string(),
            git_ref: GitRef::Branch("dual".to_string()),
            subpath: None,
        };
        manager
            .checkout_ref(repo, &source)
            .expect("checkout of pathspec-ambiguous branch should succeed");
    }

    #[test]
    fn test_cache_manager_creation() {
        let manager = CacheManager::new();
        assert!(manager.is_ok());
    }

    #[test]
    fn test_repo_path() {
        let manager = CacheManager::new().unwrap();
        let source = GitHubSource::parse("https://github.com/owner/repo").unwrap();
        let path = manager.repo_path(&source).unwrap();

        assert!(path.ends_with("github/owner/repo"));
    }

    #[test]
    fn test_repo_path_with_subpath() {
        let manager = CacheManager::new().unwrap();
        let source = GitHubSource::parse("https://github.com/owner/repo/tree/main/subdir").unwrap();
        let path = manager.repo_path(&source).unwrap();

        // Subpath should not affect cache path (repo is cached, subpath is used at read time)
        assert!(path.ends_with("github/owner/repo"));
    }

    #[test]
    fn test_parse_cache_dir_override_none() {
        assert_eq!(parse_cache_dir_override(None).unwrap(), None);
    }

    #[test]
    fn test_parse_cache_dir_override_empty_rejected() {
        let err = parse_cache_dir_override(Some(OsStr::new(""))).unwrap_err();
        assert!(err.to_string().contains("cannot be empty"));
    }

    #[test]
    fn test_parse_cache_dir_override_relative_rejected() {
        let err = parse_cache_dir_override(Some(OsStr::new("custom-cache"))).unwrap_err();
        assert!(err.to_string().contains("absolute path"));
    }

    #[test]
    fn test_parse_cache_dir_override_absolute_accepted() {
        let temp = TempDir::new().unwrap();
        let path = temp.path();
        let parsed = parse_cache_dir_override(Some(path.as_os_str())).unwrap();
        assert_eq!(parsed, Some(path.to_path_buf()));
    }

    #[test]
    fn test_default_cache_dir_function() {
        let dir = default_cache_dir().unwrap();
        assert!(dir.to_string_lossy().contains("repoverlay"));
    }

    #[test]
    fn test_cache_manager_cache_dir_accessor_uses_current_resolution() {
        let expected = std::env::var_os("REPOVERLAY_CACHE_DIR").map_or_else(
            || default_cache_dir().unwrap(),
            |value| {
                parse_cache_dir_override(Some(value.as_os_str()))
                    .unwrap()
                    .unwrap()
            },
        );

        let manager = CacheManager::new().unwrap();
        assert_eq!(manager.cache_dir(), expected.as_path());
    }

    #[test]
    fn test_configured_source_cache_path_rejects_invalid_name() {
        let temp = TempDir::new().unwrap();
        let err = configured_source_cache_path(temp.path(), "bad/name").unwrap_err();
        assert!(err.to_string().contains("path separators"));
    }

    #[test]
    fn test_configured_source_cache_path_joins_sources_namespace() {
        let temp = TempDir::new().unwrap();
        let path = configured_source_cache_path(temp.path(), "overlay").unwrap();
        assert_eq!(path, temp.path().join("sources/overlay"));
    }

    #[test]
    fn test_cache_meta_roundtrip() {
        let meta = CacheMeta {
            clone_url: "https://github.com/owner/repo.git".to_string(),
            last_fetched: Timestamp::now(),
            requested_ref: "main".to_string(),
            commit: "abc123def456789012345678901234567890abcdef".to_string(),
        };

        let serialized = sickle::to_string(&meta).unwrap();
        let deserialized: CacheMeta = sickle::from_str(&serialized).unwrap();

        assert_eq!(deserialized.clone_url, meta.clone_url);
        assert_eq!(deserialized.requested_ref, meta.requested_ref);
        assert_eq!(deserialized.commit, meta.commit);
    }

    #[test]
    fn test_list_cached_empty_cache() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let repos = manager.list_cached().unwrap();
        assert!(repos.is_empty());
    }

    #[test]
    fn test_list_cached_with_repos() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create fake cached repos
        let repo1 = temp.path().join("github/owner1/repo1");
        let repo2 = temp.path().join("github/owner2/repo2");
        fs::create_dir_all(&repo1).unwrap();
        fs::create_dir_all(&repo2).unwrap();

        let repos = manager.list_cached().unwrap();
        assert_eq!(repos.len(), 2);

        // Should be sorted by owner/repo
        assert_eq!(repos[0].owner, "owner1");
        assert_eq!(repos[0].repo, "repo1");
        assert_eq!(repos[1].owner, "owner2");
        assert_eq!(repos[1].repo, "repo2");
    }

    #[test]
    fn test_list_cached_with_metadata() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create fake cached repo with metadata
        let repo_path = temp.path().join("github/owner/repo");
        fs::create_dir_all(&repo_path).unwrap();

        let meta = CacheMeta {
            clone_url: "https://github.com/owner/repo.git".to_string(),
            last_fetched: Timestamp::now(),
            requested_ref: "main".to_string(),
            commit: "abc123".to_string(),
        };
        let meta_path = repo_path.join(".repoverlay-cache-meta.ccl");
        fs::write(&meta_path, sickle::to_string(&meta).unwrap()).unwrap();

        let repos = manager.list_cached().unwrap();
        assert_eq!(repos.len(), 1);
        assert!(repos[0].meta.is_some());
        assert_eq!(repos[0].meta.as_ref().unwrap().commit, "abc123");
    }

    #[test]
    fn test_list_cached_sources_sorted_and_skips_non_directories() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let sources_dir = temp.path().join("sources");
        fs::create_dir_all(&sources_dir).unwrap();
        fs::write(sources_dir.join("ignored.txt"), "content").unwrap();
        fs::create_dir_all(sources_dir.join("zeta")).unwrap();
        fs::create_dir_all(sources_dir.join("alpha")).unwrap();

        let sources = manager.list_cached_sources().unwrap();
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].name, "alpha");
        assert_eq!(sources[0].path, sources_dir.join("alpha"));
        assert_eq!(sources[1].name, "zeta");
        assert_eq!(sources[1].path, sources_dir.join("zeta"));
    }

    #[test]
    fn test_clear_cache_empty() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let counts = manager.clear_cache().unwrap();
        assert_eq!(counts.github, 0);
        assert_eq!(counts.sources, 0);
    }

    #[test]
    fn test_clear_cache_with_repos() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create fake cached repos
        let repo1 = temp.path().join("github/owner1/repo1");
        let repo2 = temp.path().join("github/owner1/repo2");
        fs::create_dir_all(&repo1).unwrap();
        fs::create_dir_all(&repo2).unwrap();

        let counts = manager.clear_cache().unwrap();
        assert_eq!(counts.github, 2);
        assert_eq!(counts.sources, 0);

        // Verify directory is removed
        assert!(!temp.path().join("github").exists());
    }

    #[test]
    fn test_clear_cache_sources_only() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let keep = temp.path().join("keep.txt");
        fs::write(&keep, "keep").unwrap();
        let source_path = temp.path().join("sources/alpha");
        fs::create_dir_all(&source_path).unwrap();

        let counts = manager.clear_cache().unwrap();
        assert_eq!(counts.github, 0);
        assert_eq!(counts.sources, 1);
        assert!(!temp.path().join("sources").exists());
        assert!(keep.exists());
    }

    #[test]
    fn test_clear_cache_with_both_namespaces() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        fs::create_dir_all(temp.path().join("github/owner1/repo1")).unwrap();
        fs::create_dir_all(temp.path().join("github/owner2/repo2")).unwrap();
        fs::create_dir_all(temp.path().join("sources/alpha")).unwrap();
        fs::create_dir_all(temp.path().join("sources/beta")).unwrap();
        let keep = temp.path().join("preserve.txt");
        fs::write(&keep, "keep").unwrap();

        let counts = manager.clear_cache().unwrap();
        assert_eq!(counts.github, 2);
        assert_eq!(counts.sources, 2);
        assert!(!temp.path().join("github").exists());
        assert!(!temp.path().join("sources").exists());
        assert!(keep.exists());
    }

    #[cfg(unix)]
    #[test]
    fn test_clear_cache_removes_symlinked_namespaces_without_following_targets() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let github_target = temp.path().join("github-target");
        let sources_target = temp.path().join("sources-target");
        let github_repo = github_target.join("owner/repo");
        let sources_clone = sources_target.join("alpha");
        fs::create_dir_all(&github_repo).unwrap();
        fs::create_dir_all(&sources_clone).unwrap();
        fs::write(github_repo.join("sentinel.txt"), "github-sentinel").unwrap();
        fs::write(sources_clone.join("sentinel.txt"), "sources-sentinel").unwrap();

        let github_link = temp.path().join("github");
        let sources_link = temp.path().join("sources");
        unix_fs::symlink(&github_target, &github_link).unwrap();
        unix_fs::symlink(&sources_target, &sources_link).unwrap();

        let counts = manager.clear_cache().unwrap();
        assert_eq!(counts.github, 1);
        assert_eq!(counts.sources, 1);
        assert!(github_target.exists());
        assert!(sources_target.exists());
        assert_eq!(
            fs::read_to_string(github_repo.join("sentinel.txt")).unwrap(),
            "github-sentinel"
        );
        assert_eq!(
            fs::read_to_string(sources_clone.join("sentinel.txt")).unwrap(),
            "sources-sentinel"
        );
        assert!(!github_link.exists());
        assert!(!sources_link.exists());
    }

    #[cfg(unix)]
    #[test]
    fn test_clear_cache_rejects_symlinked_cache_root() {
        let temp = TempDir::new().unwrap();
        let external_root = temp.path().join("external-root");
        let github_target = external_root.join("github");
        let sources_target = external_root.join("sources");
        let github_repo = github_target.join("owner/repo");
        let sources_clone = sources_target.join("alpha");
        fs::create_dir_all(&github_repo).unwrap();
        fs::create_dir_all(&sources_clone).unwrap();
        fs::write(github_repo.join("sentinel.txt"), "github-sentinel").unwrap();
        fs::write(sources_clone.join("sentinel.txt"), "sources-sentinel").unwrap();

        let cache_root = temp.path().join("cache-root");
        unix_fs::symlink(&external_root, &cache_root).unwrap();

        let manager = CacheManager {
            cache_dir: cache_root.clone(),
        };

        let err = manager.clear_cache().unwrap_err();
        assert!(err.to_string().contains("cache root is not a directory"));
        assert_eq!(
            fs::read_to_string(github_repo.join("sentinel.txt")).unwrap(),
            "github-sentinel"
        );
        assert_eq!(
            fs::read_to_string(sources_clone.join("sentinel.txt")).unwrap(),
            "sources-sentinel"
        );
        assert!(
            fs::symlink_metadata(&cache_root)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_remove_cached_rejects_symlinked_cache_root() {
        let temp = TempDir::new().unwrap();
        let external_root = temp.path().join("external-root");
        fs::create_dir_all(external_root.join("github/owner/repo")).unwrap();
        fs::write(
            external_root.join("github/owner/repo/sentinel.txt"),
            "repo-sentinel",
        )
        .unwrap();
        fs::create_dir_all(external_root.join("sources/alpha")).unwrap();
        fs::write(
            external_root.join("sources/alpha/sentinel.txt"),
            "source-sentinel",
        )
        .unwrap();

        let cache_root = temp.path().join("cache-root");
        unix_fs::symlink(&external_root, &cache_root).unwrap();

        let manager = CacheManager {
            cache_dir: cache_root.clone(),
        };

        let err = manager.remove_cached("owner", "repo").unwrap_err();
        assert!(err.to_string().contains("cache root is not a directory"));
        let err = manager.remove_cached_source("alpha").unwrap_err();
        assert!(err.to_string().contains("cache root is not a directory"));
        assert_eq!(
            fs::read_to_string(external_root.join("github/owner/repo/sentinel.txt")).unwrap(),
            "repo-sentinel"
        );
        assert_eq!(
            fs::read_to_string(external_root.join("sources/alpha/sentinel.txt")).unwrap(),
            "source-sentinel"
        );
        assert!(
            fs::symlink_metadata(&cache_root)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_remove_cached_rejects_symlinked_github_namespace() {
        let temp = TempDir::new().unwrap();
        let external_github = temp.path().join("external-github");
        fs::create_dir_all(external_github.join("owner/repo")).unwrap();
        fs::write(
            external_github.join("owner/repo/sentinel.txt"),
            "github-sentinel",
        )
        .unwrap();

        fs::create_dir_all(temp.path().join("sources")).unwrap();
        let github_link = temp.path().join("github");
        unix_fs::symlink(&external_github, &github_link).unwrap();

        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let err = manager.remove_cached("owner", "repo").unwrap_err();
        assert!(
            err.to_string()
                .contains("cache github namespace is not a directory")
        );
        assert_eq!(
            fs::read_to_string(external_github.join("owner/repo/sentinel.txt")).unwrap(),
            "github-sentinel"
        );
        assert!(
            fs::symlink_metadata(&github_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_remove_cached_rejects_symlinked_owner_parent() {
        let temp = TempDir::new().unwrap();
        let external_owner = temp.path().join("external-owner");
        fs::create_dir_all(external_owner.join("repo")).unwrap();
        fs::write(external_owner.join("repo/sentinel.txt"), "owner-sentinel").unwrap();

        fs::create_dir_all(temp.path().join("github")).unwrap();
        let owner_link = temp.path().join("github/owner");
        unix_fs::symlink(&external_owner, &owner_link).unwrap();

        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let err = manager.remove_cached("owner", "repo").unwrap_err();
        assert!(
            err.to_string()
                .contains("cache github owner is not a directory")
        );
        assert_eq!(
            fs::read_to_string(external_owner.join("repo/sentinel.txt")).unwrap(),
            "owner-sentinel"
        );
        assert!(
            fs::symlink_metadata(&owner_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn test_remove_cached_nonexistent() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let removed = manager.remove_cached("owner", "repo").unwrap();
        assert!(!removed);
    }

    #[test]
    fn test_remove_cached_existing() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create fake cached repo
        let repo_path = temp.path().join("github/owner/repo");
        fs::create_dir_all(&repo_path).unwrap();

        let removed = manager.remove_cached("owner", "repo").unwrap();
        assert!(removed);
        assert!(!repo_path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn test_remove_cached_symlink_entry_removes_link_only() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let target = temp.path().join("external-owner");
        let repo_target = target.join("repo");
        fs::create_dir_all(&repo_target).unwrap();
        fs::write(repo_target.join("sentinel.txt"), "repo-sentinel").unwrap();

        let repo_link = temp.path().join("github/owner/repo");
        fs::create_dir_all(temp.path().join("github/owner")).unwrap();
        unix_fs::symlink(&repo_target, &repo_link).unwrap();

        let removed = manager.remove_cached("owner", "repo").unwrap();
        assert!(removed);
        assert!(repo_target.exists());
        assert_eq!(
            fs::read_to_string(repo_target.join("sentinel.txt")).unwrap(),
            "repo-sentinel"
        );
        assert!(fs::symlink_metadata(&repo_link).is_err());
    }

    #[test]
    fn test_remove_cached_rejects_invalid_components() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let err = manager.remove_cached("bad/owner", "repo").unwrap_err();
        assert!(err.to_string().contains("path separators"));

        let err = manager.remove_cached("owner", "bad/repo").unwrap_err();
        assert!(err.to_string().contains("path separators"));
    }

    #[test]
    fn test_remove_cached_source_nonexistent() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let removed = manager.remove_cached_source("source").unwrap();
        assert!(!removed);
    }

    #[test]
    fn test_remove_cached_source_existing() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let source_path = temp.path().join("sources/source");
        fs::create_dir_all(&source_path).unwrap();

        let removed = manager.remove_cached_source("source").unwrap();
        assert!(removed);
        assert!(!source_path.exists());
        assert!(!temp.path().join("sources").exists());
    }

    #[cfg(unix)]
    #[test]
    fn test_remove_cached_source_rejects_invalid_name_before_fs_access() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let external_sources = temp.path().join("external-sources");
        fs::create_dir(&external_sources).unwrap();
        let sources_link = temp.path().join("sources");
        unix_fs::symlink(&external_sources, &sources_link).unwrap();

        let err = manager.remove_cached_source("bad/name").unwrap_err();
        assert!(err.to_string().contains("path separators"));
        assert!(external_sources.exists());
    }

    #[cfg(unix)]
    #[test]
    fn test_remove_cached_source_rejects_symlinked_sources_parent() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let external_sources = temp.path().join("external-sources");
        let external_child = external_sources.join("child");
        fs::create_dir_all(&external_child).unwrap();
        fs::write(external_child.join("payload.txt"), "content").unwrap();

        let sources_link = temp.path().join("sources");
        unix_fs::symlink(&external_sources, &sources_link).unwrap();

        let err = manager.remove_cached_source("child").unwrap_err();
        assert!(
            err.to_string()
                .contains("cache sources namespace is not a directory")
        );
        assert!(external_child.exists());
        assert!(external_child.join("payload.txt").exists());
        assert!(
            fs::symlink_metadata(&sources_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_remove_cached_source_symlink_entry_removes_link_only() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let target = temp.path().join("external-source");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("payload.txt"), "content").unwrap();

        let source_link = temp.path().join("sources/source");
        fs::create_dir_all(temp.path().join("sources")).unwrap();
        unix_fs::symlink(&target, &source_link).unwrap();

        let removed = manager.remove_cached_source("source").unwrap();
        assert!(removed);
        assert!(target.exists());
        assert!(target.join("payload.txt").exists());
        assert!(fs::symlink_metadata(&source_link).is_err());
    }

    #[test]
    fn test_remove_cached_cleans_empty_owner_dir() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create single repo for owner
        let repo_path = temp.path().join("github/owner/repo");
        fs::create_dir_all(&repo_path).unwrap();

        manager.remove_cached("owner", "repo").unwrap();

        // Owner directory should be removed since it's now empty
        assert!(!temp.path().join("github/owner").exists());
    }

    #[test]
    fn test_remove_cached_preserves_sibling_repos() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create two repos for same owner
        let repo1 = temp.path().join("github/owner/repo1");
        let repo2 = temp.path().join("github/owner/repo2");
        fs::create_dir_all(&repo1).unwrap();
        fs::create_dir_all(&repo2).unwrap();

        manager.remove_cached("owner", "repo1").unwrap();

        // Owner directory should still exist with repo2
        assert!(temp.path().join("github/owner").exists());
        assert!(repo2.exists());
    }

    #[test]
    fn test_list_cached_skips_non_directories() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create github directory with a file (not a directory)
        let github_dir = temp.path().join("github");
        fs::create_dir_all(&github_dir).unwrap();
        fs::write(github_dir.join("some_file.txt"), "content").unwrap();

        // Create actual repo directory
        let repo_path = temp.path().join("github/owner/repo");
        fs::create_dir_all(&repo_path).unwrap();

        let repos = manager.list_cached().unwrap();
        // Should only find the actual repo, not the file
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].owner, "owner");
    }

    #[test]
    fn test_check_for_updates_nonexistent_repo() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        let source = GitHubSource::parse("https://github.com/owner/repo").unwrap();
        let result = manager.check_for_updates(&source).unwrap();

        // Should return None for non-existent repo
        assert!(result.is_none());
    }

    #[test]
    fn test_check_for_updates_tag_returns_none() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create a fake cached repo
        let repo_path = temp.path().join("github/owner/repo");
        fs::create_dir_all(&repo_path).unwrap();

        // Initialize as git repo
        std::process::Command::new("git")
            .args(["init"])
            .current_dir(&repo_path)
            .output()
            .unwrap();

        // Configure git user for commit
        std::process::Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(&repo_path)
            .output()
            .unwrap();

        // Create an initial commit
        fs::write(repo_path.join("file.txt"), "content").unwrap();
        std::process::Command::new("git")
            .args(["add", "."])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(&repo_path)
            .output()
            .unwrap();

        // Parse as tag source - tags don't have "updates"
        let source = GitHubSource {
            owner: "owner".to_string(),
            repo: "repo".to_string(),
            git_ref: GitRef::Tag("v1.0.0".to_string()),
            subpath: None,
        };

        let result = manager.check_for_updates(&source).unwrap();
        // Tags don't have updates, should return None
        assert!(result.is_none());
    }

    #[test]
    fn test_check_for_updates_commit_returns_none() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create a fake cached repo
        let repo_path = temp.path().join("github/owner/repo");
        fs::create_dir_all(&repo_path).unwrap();

        // Initialize as git repo
        std::process::Command::new("git")
            .args(["init"])
            .current_dir(&repo_path)
            .output()
            .unwrap();

        // Configure git user for commit
        std::process::Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(&repo_path)
            .output()
            .unwrap();

        // Create an initial commit
        fs::write(repo_path.join("file.txt"), "content").unwrap();
        std::process::Command::new("git")
            .args(["add", "."])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(&repo_path)
            .output()
            .unwrap();

        // Parse as commit source - commits don't have "updates"
        let source = GitHubSource {
            owner: "owner".to_string(),
            repo: "repo".to_string(),
            git_ref: GitRef::Commit("abc123def456".to_string()),
            subpath: None,
        };

        let result = manager.check_for_updates(&source).unwrap();
        // Commits don't have updates, should return None
        assert!(result.is_none());
    }

    #[test]
    fn test_load_meta_returns_none_for_missing_file() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create a repo directory without metadata
        let repo_path = temp.path().join("github/owner/repo");
        fs::create_dir_all(&repo_path).unwrap();

        let meta = manager.load_meta(&repo_path);
        assert!(meta.is_none());
    }

    #[test]
    fn test_load_meta_returns_none_for_invalid_content() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create a repo directory with invalid metadata
        let repo_path = temp.path().join("github/owner/repo");
        fs::create_dir_all(&repo_path).unwrap();
        fs::write(
            repo_path.join(".repoverlay-cache-meta.ccl"),
            "invalid { not valid ccl",
        )
        .unwrap();

        let meta = manager.load_meta(&repo_path);
        assert!(meta.is_none());
    }

    #[test]
    fn test_save_and_load_meta_roundtrip() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create a repo directory
        let repo_path = temp.path().join("github/owner/repo");
        fs::create_dir_all(&repo_path).unwrap();

        let source = GitHubSource {
            owner: "owner".to_string(),
            repo: "repo".to_string(),
            git_ref: GitRef::Branch("main".to_string()),
            subpath: None,
        };

        // Save metadata
        manager
            .save_meta(&repo_path, &source, "abc123def456")
            .unwrap();

        // Load and verify
        let meta = manager.load_meta(&repo_path).unwrap();
        assert_eq!(meta.commit, "abc123def456");
        assert_eq!(meta.requested_ref, "main");
        assert!(meta.clone_url.contains("github.com"));
    }

    #[test]
    fn test_get_current_commit_fails_on_non_git_dir() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create a directory that is not a git repo
        let non_git_path = temp.path().join("not-a-repo");
        fs::create_dir_all(&non_git_path).unwrap();

        let result = manager.get_current_commit(&non_git_path);
        assert!(result.is_err());
    }

    #[test]
    fn test_get_current_commit_succeeds_on_git_repo() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create a git repo with a commit
        let repo_path = temp.path().join("repo");
        fs::create_dir_all(&repo_path).unwrap();

        std::process::Command::new("git")
            .args(["init"])
            .current_dir(&repo_path)
            .output()
            .unwrap();

        std::process::Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(&repo_path)
            .output()
            .unwrap();

        fs::write(repo_path.join("file.txt"), "content").unwrap();
        std::process::Command::new("git")
            .args(["add", "."])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(&repo_path)
            .output()
            .unwrap();

        let result = manager.get_current_commit(&repo_path);
        assert!(result.is_ok());
        let commit = result.unwrap();
        assert_eq!(commit.len(), 40); // SHA-1 hash is 40 hex chars
    }

    #[test]
    fn test_ref_exists_returns_true_for_existing_ref() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create a git repo with a commit
        let repo_path = temp.path().join("repo");
        fs::create_dir_all(&repo_path).unwrap();

        std::process::Command::new("git")
            .args(["init"])
            .current_dir(&repo_path)
            .output()
            .unwrap();

        std::process::Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(&repo_path)
            .output()
            .unwrap();

        fs::write(repo_path.join("file.txt"), "content").unwrap();
        std::process::Command::new("git")
            .args(["add", "."])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(&repo_path)
            .output()
            .unwrap();

        // HEAD should exist
        let result = manager.ref_exists(&repo_path, "HEAD").unwrap();
        assert!(result);
    }

    #[test]
    fn test_ref_exists_returns_false_for_nonexistent_ref() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create a git repo with a commit
        let repo_path = temp.path().join("repo");
        fs::create_dir_all(&repo_path).unwrap();

        std::process::Command::new("git")
            .args(["init"])
            .current_dir(&repo_path)
            .output()
            .unwrap();

        std::process::Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(&repo_path)
            .output()
            .unwrap();

        fs::write(repo_path.join("file.txt"), "content").unwrap();
        std::process::Command::new("git")
            .args(["add", "."])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(&repo_path)
            .output()
            .unwrap();

        // This branch doesn't exist
        let result = manager
            .ref_exists(&repo_path, "origin/nonexistent-branch")
            .unwrap();
        assert!(!result);
    }

    #[test]
    #[cfg(unix)]
    fn save_meta_fails_gracefully_when_dir_read_only() {
        use std::os::unix::fs::PermissionsExt;

        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };
        let repo_path = temp.path().join("github/owner/repo");
        fs::create_dir_all(&repo_path).unwrap();

        // Make directory read-only so save_meta cannot write
        fs::set_permissions(&repo_path, fs::Permissions::from_mode(0o555)).unwrap();

        let source = GitHubSource::parse("https://github.com/owner/repo").unwrap();
        let result = manager.save_meta(
            &repo_path,
            &source,
            "abc123def456789012345678901234567890abcd",
        );

        // Restore permissions before asserting (so temp dir cleanup works)
        fs::set_permissions(&repo_path, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(
            result.is_err(),
            "save_meta should return Err when directory is read-only"
        );
    }

    #[test]
    fn ensure_cached_propagates_git_errors_cleanly() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };
        let source = GitHubSource::parse("https://github.com/owner/repo").unwrap();
        let repo_path = manager.repo_path(&source).unwrap();

        // Create directory to trigger the "cache hit" branch (update=false path)
        // but it's not a real git repo, so checkout_ref will fail
        fs::create_dir_all(&repo_path).unwrap();

        // ensure_cached(update=false): exists -> checkout_ref -> git checkout -> Err
        let result = manager.ensure_cached(&source, false);
        assert!(
            result.is_err(),
            "ensure_cached should propagate git error, not panic"
        );
        // Verify it's a meaningful error (not just empty)
        let err_str = result.unwrap_err().to_string();
        assert!(!err_str.is_empty(), "error message should not be empty");
    }

    #[test]
    fn test_list_cached_skips_files_in_owner_directory() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create owner directory with a file instead of repo dir
        let owner_dir = temp.path().join("github/owner");
        fs::create_dir_all(&owner_dir).unwrap();
        fs::write(owner_dir.join("not-a-repo.txt"), "content").unwrap();

        // Also create a real repo
        let repo_path = temp.path().join("github/owner/real-repo");
        fs::create_dir_all(&repo_path).unwrap();

        let repos = manager.list_cached().unwrap();
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].repo, "real-repo");
    }

    /// Test that `clone_repo` propagates errors for non-existent repos.
    /// This catches the mutant that replaces `clone_repo -> Result<()>` with `Ok(())`.
    #[test]
    fn clone_repo_propagates_errors_for_invalid_repo() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };
        let source =
            GitHubSource::parse("https://github.com/owner/non-existent-repo-12345").unwrap();
        let target = temp.path().join("target");

        // Attempt to clone a repo that definitely doesn't exist
        let result = manager.clone_repo(&source, &target);

        // Should return an error, not Ok(())
        assert!(
            result.is_err(),
            "clone_repo should return Err for invalid repo, not Ok(())"
        );
        // Verify the error has a non-empty message (exact wording varies by git version)
        let err = result.unwrap_err();
        assert!(
            !err.to_string().is_empty(),
            "error message should not be empty"
        );
    }

    /// Test that `check_for_updates` handles git fetch failures gracefully.
    /// This catches mutants that would change the graceful degradation behavior.
    #[test]
    fn check_for_updates_handles_fetch_failure_gracefully() {
        let temp = TempDir::new().unwrap();
        let manager = CacheManager {
            cache_dir: temp.path().to_path_buf(),
        };

        // Create a fake repo directory that isn't a valid git repo
        let fake_repo = temp.path().join("github/owner/repo");
        fs::create_dir_all(&fake_repo).unwrap();

        // Initialize a bare git repo in it (not a full clone)
        let output = Command::new("git")
            .args(["init", "--bare"])
            .current_dir(&fake_repo)
            .output()
            .unwrap();

        assert!(output.status.success(), "git init should succeed");

        let source = GitHubSource::parse("https://github.com/owner/repo").unwrap();

        // check_for_updates should return Ok(None) when fetch fails, not propagate the error
        let result = manager.check_for_updates(&source);
        assert!(
            result.is_ok(),
            "check_for_updates should handle fetch failure gracefully"
        );
        assert!(
            result.unwrap().is_none(),
            "check_for_updates should return None when fetch fails"
        );
    }
}
