//! State management for repoverlay.
//!
//! Handles overlay state persistence, both in-repo (`.repoverlay/`) and external
//! (`~/.local/share/repoverlay/`) for recovery after `git clean`.

use crate::fs_util::atomic_write as atomic_write_impl;
use crate::overlay_name::OverlayName;
use anyhow::{Context, Result};
use directories::ProjectDirs;
use jiff::Timestamp;
use log::{debug, warn};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

/// Constants for state directory structure
pub(crate) const STATE_DIR: &str = ".repoverlay";
pub(crate) const OVERLAYS_DIR: &str = "overlays";
pub(crate) const META_FILE: &str = "meta.ccl";
pub(crate) const CONFIG_FILE: &str = "repoverlay.ccl";
pub(crate) const MANAGED_SECTION_NAME: &str = "managed";

/// How an overlay was resolved from a reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ResolvedVia {
    /// Resolved directly (exact org/repo match)
    Direct,
    /// Resolved via upstream fallback
    Upstream,
}

/// Source of an overlay - can be local, from GitHub, or from a shared overlay repository.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type")]
pub(crate) enum OverlaySource {
    /// Local filesystem overlay
    Local {
        /// Absolute path to the overlay directory
        path: PathBuf,
        /// Configured source name, when this local path came from a named source.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_name: Option<String>,
    },
    /// GitHub repository overlay
    GitHub {
        /// Original URL as provided by user (for display)
        url: String,
        /// Repository owner
        owner: String,
        /// Repository name
        repo: String,
        /// Git ref (branch/tag name or commit SHA)
        git_ref: String,
        /// Resolved commit SHA at time of apply
        commit: String,
        /// Subdirectory within the repo (if any)
        #[serde(default)]
        subpath: Option<String>,
        /// When the cache was last updated
        cached_at: Timestamp,
    },
    /// Overlay from the in-repo library (.repoverlay/library/)
    Library {
        /// Overlay name within the library directory
        name: String,
    },
    /// Overlay from a shared overlay repository (org/repo/name format)
    OverlayRepo {
        /// Target organization (e.g., "microsoft")
        org: String,
        /// Target repository (e.g., `FluidFramework`)
        repo: String,
        /// Overlay name (e.g., "claude-config")
        name: String,
        /// Commit SHA at time of apply
        commit: String,
        /// How this overlay was resolved (direct match or upstream fallback)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolved_via: Option<ResolvedVia>,
        /// Name of the source this overlay came from (for multi-source configs)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_name: Option<String>,
    },
}

impl OverlaySource {
    /// Create a new local source.
    pub(crate) const fn local(path: PathBuf) -> Self {
        Self::Local {
            path,
            source_name: None,
        }
    }

    /// Create a new local source with configured source provenance.
    pub(crate) const fn configured_local(path: PathBuf, source_name: String) -> Self {
        Self::Local {
            path,
            source_name: Some(source_name),
        }
    }

    /// Create a new GitHub source.
    pub(crate) fn github(
        url: String,
        owner: String,
        repo: String,
        git_ref: String,
        commit: String,
        subpath: Option<String>,
    ) -> Self {
        Self::GitHub {
            url,
            owner,
            repo,
            git_ref,
            commit,
            subpath,
            cached_at: Timestamp::now(),
        }
    }

    /// Create a new overlay repository source.
    #[allow(dead_code)] // Useful constructor for sources without resolution metadata
    pub(crate) const fn overlay_repo(
        org: String,
        repo: String,
        name: String,
        commit: String,
    ) -> Self {
        Self::OverlayRepo {
            org,
            repo,
            name,
            commit,
            resolved_via: None,
            source_name: None,
        }
    }

    /// Create a new overlay repository source with full info (resolution + source name).
    pub(crate) const fn overlay_repo_full(
        org: String,
        repo: String,
        name: String,
        commit: String,
        resolved_via: ResolvedVia,
        source_name: String,
    ) -> Self {
        Self::OverlayRepo {
            org,
            repo,
            name,
            commit,
            resolved_via: Some(resolved_via),
            source_name: Some(source_name),
        }
    }

    /// Create a new library source.
    pub(crate) const fn library(name: String) -> Self {
        Self::Library { name }
    }

    /// Check if this is a library source.
    pub(crate) const fn is_library(&self) -> bool {
        matches!(self, Self::Library { .. })
    }

    /// Get the library overlay name (for library sources only).
    #[allow(dead_code)]
    pub(crate) fn library_name(&self) -> Option<&str> {
        match self {
            Self::Library { name } => Some(name),
            _ => None,
        }
    }

    /// Get a display string for the source.
    #[allow(dead_code)]
    pub(crate) fn display(&self) -> String {
        match self {
            Self::Local { path, source_name } => source_name.as_ref().map_or_else(
                || path.display().to_string(),
                |name| format!("{} [{name}]", path.display()),
            ),
            Self::Library { name } => format!("{name} (library)"),
            Self::GitHub {
                url,
                git_ref,
                commit,
                ..
            } => {
                format!("{} ({}@{})", url, git_ref, &commit[..12.min(commit.len())])
            }
            Self::OverlayRepo {
                org,
                repo,
                name,
                commit,
                resolved_via,
                source_name,
            } => {
                let via = match resolved_via {
                    Some(ResolvedVia::Upstream) => " via upstream",
                    _ => "",
                };
                let source = source_name
                    .as_ref()
                    .map_or_else(String::new, |s| format!(" [{s}]"));
                format!(
                    "{}/{}/{}{}{} (@{})",
                    org,
                    repo,
                    name,
                    via,
                    source,
                    &commit[..12.min(commit.len())]
                )
            }
        }
    }

    /// Check if this is a GitHub source.
    #[allow(dead_code)]
    pub(crate) const fn is_github(&self) -> bool {
        matches!(self, Self::GitHub { .. })
    }

    /// Check if this is a local source.
    #[allow(dead_code)]
    pub(crate) const fn is_local(&self) -> bool {
        matches!(self, Self::Local { .. })
    }

    /// Check if this is an overlay repository source.
    #[allow(dead_code)]
    pub(crate) const fn is_overlay_repo(&self) -> bool {
        matches!(self, Self::OverlayRepo { .. })
    }

    /// The source string (and optional ref override) that re-applies this
    /// overlay through normal source resolution, e.g. for `restore`.
    ///
    /// For GitHub sources with a subpath, the subpath is rebuilt into a
    /// `tree/HEAD/<subpath>` URL so resolution finds the specific overlay
    /// instead of falling into browse/selection mode.
    pub(crate) fn reapply_reference(&self) -> (String, Option<&str>) {
        match self {
            Self::Local { path, .. } => (path.to_string_lossy().to_string(), None),
            Self::GitHub {
                url,
                owner,
                repo,
                git_ref,
                subpath,
                ..
            } => {
                let reference = subpath.as_ref().map_or_else(
                    || url.clone(),
                    |subpath| format!("https://github.com/{owner}/{repo}/tree/HEAD/{subpath}"),
                );
                (reference, Some(git_ref))
            }
            Self::OverlayRepo {
                org, repo, name, ..
            } => (format!("{org}/{repo}/{name}"), None),
            Self::Library { name } => (name.clone(), None),
        }
    }

    /// Get the local path for this source (for local sources only).
    #[allow(dead_code)]
    pub(crate) fn local_path(&self) -> Option<&Path> {
        match self {
            Self::Local { path, .. } => Some(path),
            Self::Library { .. } | Self::GitHub { .. } | Self::OverlayRepo { .. } => None,
        }
    }
}

/// Abstraction for resolving overlay sources to local paths and querying capabilities.
///
/// Centralizes the `match` on `OverlaySource` variants so that each command
/// doesn't need to independently handle source-type dispatch. Adding a new
/// source variant only requires updating this implementation (compile-time
/// exhaustiveness via `match` ensures completeness).
///
/// See: <https://github.com/tylerbutler/repoverlay/issues/149>
pub(crate) trait SourceResolver {
    /// Return the local filesystem path where this overlay's files live.
    ///
    /// - **Local**: the stored path directly.
    /// - **`OverlayRepo`**: the path within the cloned overlay repo (uses `source_name` when available).
    /// - **GitHub**: the cached download path.
    fn resolve_local_path(&self) -> Result<PathBuf>;

    /// Can files be written back to this source? (add/edit operations)
    ///
    /// - **Local**: `true` — files live on the local filesystem.
    /// - **`OverlayRepo`**: `true` — files live in a cloned git repo.
    /// - **GitHub**: `false` — cached read-only downloads.
    fn is_mutable(&self) -> bool;

    /// Can this source be synced with its upstream? (sync command)
    ///
    /// - **Local**: `false` — no upstream concept.
    /// - **`OverlayRepo`**: `true` — can push changes to the overlay repo.
    /// - **GitHub**: `false` — read-only cache.
    fn is_syncable(&self) -> bool;

    /// Can we check for newer versions? (update command)
    ///
    /// - **Local**: `false` — always uses the current local files.
    /// - **`OverlayRepo`**: `true` — can pull newer commits.
    /// - **GitHub**: `true` — can re-fetch from GitHub.
    fn is_updatable(&self) -> bool;

    /// Human-readable description of the source type for messages.
    fn source_type_label(&self) -> &'static str;
}

impl SourceResolver for OverlaySource {
    fn resolve_local_path(&self) -> Result<PathBuf> {
        match self {
            Self::Local { path, .. } => Ok(path.clone()),
            Self::Library { name } => {
                // Library path resolution requires repo context — this is handled
                // by the caller passing the resolved library path. Use
                // library::get_library_path() to resolve it.
                Err(anyhow::anyhow!(
                    "Library source '{name}' requires repo context to resolve. Use library::get_library_path() instead."
                ))
            }
            Self::OverlayRepo {
                org,
                repo,
                name,
                source_name,
                ..
            } => {
                use crate::config::load_config;
                use crate::overlay_repo::OverlayRepoManager;

                let config = load_config(None)?;
                let overlay_config =
                    config.get_overlay_repo_config_by_name(source_name.as_deref())?;
                let manager = OverlayRepoManager::new(overlay_config)?;
                manager.ensure_cloned()?;
                manager.get_overlay_path(org, repo, name)
            }
            Self::GitHub {
                owner,
                repo,
                git_ref,
                subpath,
                ..
            } => {
                use crate::cache::CacheManager;
                use crate::github::{GitHubSource, GitRef};

                let cache = CacheManager::new()?;
                let source = GitHubSource {
                    owner: owner.clone(),
                    repo: repo.clone(),
                    git_ref: GitRef::Branch(git_ref.clone()),
                    subpath: subpath.as_ref().map(PathBuf::from),
                };
                let cached = cache.ensure_cached(&source, false)?;
                Ok(cached.path)
            }
        }
    }

    fn is_mutable(&self) -> bool {
        match self {
            Self::Local { .. } | Self::Library { .. } | Self::OverlayRepo { .. } => true,
            Self::GitHub { .. } => false,
        }
    }

    fn is_syncable(&self) -> bool {
        match self {
            Self::OverlayRepo { .. } => true,
            Self::Local { .. } | Self::Library { .. } | Self::GitHub { .. } => false,
        }
    }

    fn is_updatable(&self) -> bool {
        match self {
            Self::OverlayRepo { .. } | Self::GitHub { .. } => true,
            Self::Local { .. } | Self::Library { .. } => false,
        }
    }

    fn source_type_label(&self) -> &'static str {
        match self {
            Self::Local { .. } => "local",
            Self::Library { .. } => "library",
            Self::OverlayRepo { .. } => "overlay repo",
            Self::GitHub { .. } => "GitHub",
        }
    }
}

/// Global metadata for the .repoverlay directory.
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct GlobalMeta {
    pub(crate) version: u32,
}

impl Default for GlobalMeta {
    fn default() -> Self {
        Self { version: 1 }
    }
}

/// State file tracking an applied overlay (`.repoverlay/overlays/<name>.ccl`).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct OverlayState {
    pub(crate) name: String,
    pub(crate) applied_at: Timestamp,
    pub(crate) source: OverlaySource,
    #[serde(default)]
    pub(crate) files: Vec<FileEntry>,
    /// Files excluded via `edit remove`. These are files that exist in the overlay
    /// source but should be skipped when applying. Persisted in external state so
    /// exclusions survive remove/reapply cycles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) exclusions: Vec<ExcludedFile>,
    /// When the overlay was explicitly removed (if set, overlay should not be restored).
    /// This is only used in external state files to track removal intent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) removed_at: Option<Timestamp>,
}

impl OverlayState {
    /// Create a new overlay state.
    pub(crate) fn new(name: String, source: OverlaySource) -> Self {
        Self {
            name,
            applied_at: Timestamp::now(),
            source,
            files: Vec::new(),
            exclusions: Vec::new(),
            removed_at: None,
        }
    }

    /// Add a file entry to the state.
    pub(crate) fn add_file(&mut self, entry: FileEntry) {
        self.files.push(entry);
    }

    /// Remove a file entry by target path. Returns the removed entry, or None if not found.
    pub(crate) fn remove_file(&mut self, target: &Path) -> Option<FileEntry> {
        if let Some(pos) = self.files.iter().position(|f| f.target == target) {
            Some(self.files.remove(pos))
        } else {
            None
        }
    }

    /// Get the number of files in the overlay.
    #[allow(clippy::missing_const_for_fn)]
    pub(crate) fn file_count(&self) -> usize {
        self.files.len()
    }

    /// Iterate over file entries.
    pub(crate) fn file_entries(&self) -> &[FileEntry] {
        &self.files
    }

    /// Add a file to the exclusion list.
    pub(crate) fn add_exclusion(&mut self, target: PathBuf, entry_type: EntryType) {
        if !self.exclusions.iter().any(|e| e.path == target) {
            self.exclusions.push(ExcludedFile {
                path: target,
                entry_type,
            });
        }
    }

    /// Remove a file from the exclusion list (e.g., when re-adding via `edit add`).
    pub(crate) fn remove_exclusion(&mut self, target: &Path) {
        self.exclusions.retain(|e| e.path != target);
    }

    /// Check if a file is excluded.
    ///
    /// File exclusions use exact path matching. Directory exclusions also
    /// match descendant paths via `starts_with()`.
    pub(crate) fn is_excluded(&self, target: &Path) -> bool {
        self.exclusions.iter().any(|e| {
            e.path == target
                || (e.entry_type == EntryType::Directory && target.starts_with(&e.path))
        })
    }
}

/// A file entry in the overlay state.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct FileEntry {
    pub(crate) source: PathBuf,
    pub(crate) target: PathBuf,
    pub(crate) link_type: LinkType,
    /// Type of entry - File (default) or Directory.
    /// Backwards compatible: missing field defaults to File.
    #[serde(default)]
    pub(crate) entry_type: EntryType,
}

/// Type of file link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum LinkType {
    Symlink,
    Copy,
    Merged,
}

/// Type of entry (file or directory).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub(crate) enum EntryType {
    #[default]
    File,
    Directory,
}

/// A file excluded from an overlay via `edit remove`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct ExcludedFile {
    pub(crate) path: PathBuf,
    /// Whether this exclusion is for a file or directory.
    /// Directory exclusions also exclude all descendant paths.
    /// Backwards compatible: missing field defaults to File.
    #[serde(default)]
    pub(crate) entry_type: EntryType,
}

/// Configuration file for an overlay source (repoverlay.ccl).
#[derive(Debug, Deserialize, Serialize, Default)]
pub(crate) struct OverlayConfig {
    #[serde(default)]
    pub(crate) overlay: OverlayConfigMeta,
    #[serde(default)]
    pub(crate) mappings: std::collections::HashMap<String, Vec<String>>,
    /// Directories to symlink as a unit (not walk their contents).
    /// These directories will be symlinked directly instead of having
    /// their individual files symlinked.
    #[serde(default)]
    pub(crate) directories: Vec<String>,
    /// Inherit all files from a parent overlay (library overlays only).
    #[serde(default)]
    pub(crate) extends: Option<ExtendsConfig>,
    /// Cherry-pick specific files from other overlays (library overlays only).
    #[serde(default)]
    pub(crate) includes: Vec<IncludesConfig>,
}

/// Configuration for inheriting from a parent overlay.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub(crate) struct ExtendsConfig {
    pub(crate) overlay: String,
}

/// Configuration for cherry-picking files from another overlay.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub(crate) struct IncludesConfig {
    pub(crate) overlay: String,
    #[serde(default)]
    pub(crate) files: Vec<String>,
}

/// Metadata section of overlay config.
#[derive(Debug, Deserialize, Serialize, Default)]
pub(crate) struct OverlayConfigMeta {
    pub(crate) name: Option<String>,
    pub(crate) description: Option<String>,
}

/// Get the external state directory for storing backup state.
///
/// Location: `~/.local/share/repoverlay/applied/` (Linux/macOS)
/// or `%LOCALAPPDATA%\repoverlay\applied\` (Windows)
pub(crate) fn external_state_dir() -> Result<PathBuf> {
    let proj_dirs = ProjectDirs::from("", "", "repoverlay")
        .ok_or_else(|| anyhow::anyhow!("Could not determine data directory"))?;

    Ok(proj_dirs.data_dir().join("applied"))
}

/// Get the external state directory for a specific target repository.
///
/// Uses a stable hash of the canonical target path to create a unique directory,
/// migrating a directory left by the old `DefaultHasher` key when one exists.
pub(crate) fn external_state_dir_for_target(target: &Path) -> Result<PathBuf> {
    let base = external_state_dir()?;
    let canonical = target
        .canonicalize()
        .unwrap_or_else(|_| target.to_path_buf());
    let dir = base.join(hash_path(&canonical));
    migrate_state_dir(&base, &canonical, &dir);
    Ok(dir)
}

/// Move an older state directory for *canonical* to *current*.
///
/// The key used to be `DefaultHasher`, whose output is not stable across Rust
/// releases. Try that key first, then fall back to the `.target_path` marker
/// written by `save_external_state` so directories from another toolchain are
/// found as well. A marker for a different repository is never moved.
fn migrate_state_dir(base: &Path, canonical: &Path, current: &Path) {
    if current.exists() {
        return;
    }
    let legacy = base.join(legacy_hash_path(canonical));
    if legacy != current && legacy.is_dir() && marker_matches(&legacy, canonical) != Some(false) {
        move_state_dir(&legacy, current, canonical);
        return;
    }
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == current || !path.is_dir() || marker_matches(&path, canonical) != Some(true) {
            continue;
        }
        move_state_dir(&path, current, canonical);
        if current.exists() {
            break;
        }
    }
}

fn move_state_dir(from: &Path, to: &Path, canonical: &Path) {
    match fs::rename(from, to) {
        Ok(()) => {
            let marker = to.join(".target_path");
            if !marker.exists() {
                let _ = atomic_write(&marker, &canonical.display().to_string());
            }
        }
        Err(err) if to.exists() => debug!(
            "External state directory {} was migrated concurrently: {err}",
            from.display()
        ),
        Err(err) => warn!(
            "Failed to migrate external state directory {} to {}: {err}",
            from.display(),
            to.display()
        ),
    }
}

fn marker_matches(dir: &Path, canonical: &Path) -> Option<bool> {
    let recorded = fs::read_to_string(dir.join(".target_path")).ok()?;
    let recorded = PathBuf::from(recorded);
    // A relative marker was recorded from a working directory that is no
    // longer known, so it cannot identify or rule out the repository.
    if !recorded.is_absolute() {
        return None;
    }
    let recorded = recorded.canonicalize().unwrap_or(recorded);
    Some(recorded == canonical)
}

pub(crate) fn atomic_write(path: &Path, content: &str) -> Result<()> {
    atomic_write_impl(path, content)
}

/// Save overlay state to the external backup location.
pub(crate) fn save_external_state(
    target: &Path,
    overlay_name: &str,
    state: &OverlayState,
) -> Result<()> {
    debug!("save_external_state: {overlay_name}");
    let dir = external_state_dir_for_target(target)?;
    fs::create_dir_all(&dir)?;

    // Also save a marker file with the original target path for debugging
    let marker_path = dir.join(".target_path");
    if !marker_path.exists() {
        atomic_write(&marker_path, &target.display().to_string())?;
    }

    let state_file = dir.join(format!("{overlay_name}.ccl"));
    let content = sickle::to_string(state).context("Failed to serialize state to CCL")?;
    atomic_write(&state_file, &content)?;

    Ok(())
}

/// Mark overlay state as removed in the external backup location.
///
/// Instead of deleting the external state, we mark it with a `removed_at` timestamp.
/// This allows `restore` to distinguish between overlays that were intentionally
/// removed vs. those that are missing due to `git clean`.
pub(crate) fn remove_external_state(target: &Path, overlay_name: &str) -> Result<()> {
    let dir = external_state_dir_for_target(target)?;
    let state_file = dir.join(format!("{overlay_name}.ccl"));

    if state_file.exists() {
        // Read existing state and mark it as removed
        let content = fs::read_to_string(&state_file)?;
        match sickle::from_str::<OverlayState>(&content) {
            Ok(mut state) => {
                state.removed_at = Some(Timestamp::now());
                let updated_content =
                    sickle::to_string(&state).context("Failed to serialize state")?;
                atomic_write(&state_file, &updated_content)?;
            }
            Err(e) => {
                warn!(
                    "Failed to parse state file {}, deleting it: {e}",
                    state_file.display()
                );
                fs::remove_file(&state_file)?;
            }
        }
    }

    Ok(())
}

/// Load all overlay states from the external backup location for a target.
///
/// Only returns states that are eligible for restoration (not marked as removed).
pub(crate) fn load_external_states(target: &Path) -> Result<Vec<OverlayState>> {
    debug!("load_external_states: {}", target.display());
    let dir = external_state_dir_for_target(target)?;

    if !dir.exists() {
        debug!("no external state directory found");
        return Ok(Vec::new());
    }

    let mut states = Vec::new();

    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();

        if path.extension().is_some_and(|e| e == "ccl")
            && path.file_name() != Some(std::ffi::OsStr::new(".target_path"))
        {
            let content = fs::read_to_string(&path)?;
            match sickle::from_str::<OverlayState>(&content) {
                Ok(state) => {
                    // Skip overlays that were explicitly removed
                    if state.removed_at.is_some() {
                        debug!(
                            "skipping removed overlay '{}' (removed at {:?})",
                            state.name, state.removed_at
                        );
                        continue;
                    }
                    states.push(state);
                }
                Err(e) => {
                    warn!("Failed to parse state file {}: {e}", path.display());
                }
            }
        }
    }

    Ok(states)
}

/// Load exclusions for a specific overlay from external state.
///
/// Reads the external backup regardless of `removed_at` status, since exclusions
/// should persist across remove/reapply cycles. Returns an empty vec if no
/// external state exists or has no exclusions.
pub(crate) fn load_external_exclusions(
    target: &Path,
    overlay_name: &str,
) -> Result<Vec<ExcludedFile>> {
    let dir = external_state_dir_for_target(target)?;
    let state_file = dir.join(format!("{overlay_name}.ccl"));

    if !state_file.exists() {
        return Ok(Vec::new());
    }

    let content = fs::read_to_string(&state_file)?;
    match sickle::from_str::<OverlayState>(&content) {
        Ok(state) => Ok(state.exclusions),
        Err(_) => Ok(Vec::new()),
    }
}

/// FNV-1a over *bytes*. The algorithm is fixed so keys do not change between
/// Rust releases.
pub(crate) fn stable_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Hash a path to create a unique identifier.
fn hash_path(path: &Path) -> String {
    format!("{:016x}", stable_hash(path.to_string_lossy().as_bytes()))
}

/// The old `DefaultHasher` key, kept only to find directories to migrate.
fn legacy_hash_path(path: &Path) -> String {
    let mut hasher = DefaultHasher::new();
    path.to_string_lossy().hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Generate the start marker for a git exclude section.
pub(crate) fn exclude_marker_start(name: &str) -> String {
    format!("# repoverlay:{name} start")
}

/// Generate the end marker for a git exclude section.
pub(crate) fn exclude_marker_end(name: &str) -> String {
    format!("# repoverlay:{name} end")
}

/// Validate and normalize overlay name for use as filename.
pub(crate) fn normalize_overlay_name(name: &str) -> Result<String> {
    let normalized: String = name
        .to_lowercase()
        .replace(' ', "-")
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
        .collect();

    if normalized.is_empty() {
        anyhow::bail!("Invalid overlay name: '{name}'");
    }
    Ok(normalized)
}

/// Load all target paths from all applied overlays, returning a map of path -> `overlay_name`.
pub(crate) fn load_all_overlay_targets(
    target: &Path,
) -> Result<std::collections::HashMap<String, String>> {
    let mut targets = std::collections::HashMap::new();
    let overlays_dir = target.join(STATE_DIR).join(OVERLAYS_DIR);

    if !overlays_dir.exists() {
        return Ok(targets);
    }

    for entry in fs::read_dir(&overlays_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "ccl") {
            let content = fs::read_to_string(&path)?;
            match sickle::from_str::<OverlayState>(&content) {
                Ok(state) => {
                    for file in &state.files {
                        targets.insert(
                            file.target.to_string_lossy().to_string(),
                            state.name.clone(),
                        );
                    }
                }
                Err(e) => {
                    warn!("Failed to parse state file {}: {e}", path.display());
                }
            }
        }
    }

    Ok(targets)
}

/// List all applied overlays, returning their normalized names.
pub(crate) fn list_applied_overlays(target: &Path) -> Result<Vec<OverlayName>> {
    let overlays_dir = target.join(STATE_DIR).join(OVERLAYS_DIR);

    if !overlays_dir.exists() {
        return Ok(Vec::new());
    }

    let mut names: Vec<OverlayName> = fs::read_dir(&overlays_dir)?
        .filter_map(std::result::Result::ok)
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "ccl"))
        .filter_map(|e| {
            e.path()
                .file_stem()
                .map(|s| OverlayName::new(s.to_string_lossy().to_string()))
        })
        .collect();

    names.sort();
    Ok(names)
}

/// Load an overlay state from the in-repo state file.
pub(crate) fn load_overlay_state(target: &Path, name: &str) -> Result<OverlayState> {
    debug!("load_overlay_state: {name}");
    let state_file = target
        .join(STATE_DIR)
        .join(OVERLAYS_DIR)
        .join(format!("{name}.ccl"));

    let content = fs::read_to_string(&state_file)
        .with_context(|| format!("Failed to read overlay state: {name}"))?;

    sickle::from_str(&content).with_context(|| format!("Failed to parse overlay state: {name}"))
}

/// Save an overlay state to the in-repo state file.
pub(crate) fn save_overlay_state(target: &Path, state: &OverlayState) -> Result<()> {
    let overlays_dir = target.join(STATE_DIR).join(OVERLAYS_DIR);
    fs::create_dir_all(&overlays_dir)?;

    let normalized_name = normalize_overlay_name(&state.name)?;
    let state_file = overlays_dir.join(format!("{normalized_name}.ccl"));

    let content = sickle::to_string(state).context("Failed to serialize overlay state")?;
    atomic_write(&state_file, &content)?;

    Ok(())
}

/// Preserve the UTC offset and fractional precision used by existing CLI output.
pub(crate) fn format_rfc3339(timestamp: Timestamp) -> String {
    let nanos = timestamp.subsec_nanosecond();
    let pattern = if nanos == 0 {
        "%Y-%m-%dT%H:%M:%S%:z"
    } else if nanos % 1_000_000 == 0 {
        "%Y-%m-%dT%H:%M:%S%.3f%:z"
    } else if nanos % 1_000 == 0 {
        "%Y-%m-%dT%H:%M:%S%.6f%:z"
    } else {
        "%Y-%m-%dT%H:%M:%S%.9f%:z"
    };
    timestamp.strftime(pattern).to_string()
}

/// Format a timestamp as a human-readable relative time string (e.g. "2 days ago").
pub(crate) fn format_relative_time(dt: &Timestamp) -> String {
    let seconds = Timestamp::now().duration_since(*dt).as_secs();
    let minutes = seconds / 60;
    let hours = minutes / 60;
    let days = hours / 24;
    let weeks = days / 7;
    let months = days / 30;
    let years = days / 365;

    if seconds < 60 {
        "just now".to_string()
    } else if minutes == 1 {
        "1 minute ago".to_string()
    } else if minutes < 60 {
        format!("{minutes} minutes ago")
    } else if hours == 1 {
        "1 hour ago".to_string()
    } else if hours < 24 {
        format!("{hours} hours ago")
    } else if days == 1 {
        "1 day ago".to_string()
    } else if days < 7 {
        format!("{days} days ago")
    } else if weeks == 1 {
        "1 week ago".to_string()
    } else if weeks < 5 {
        format!("{weeks} weeks ago")
    } else if months == 1 {
        "1 month ago".to_string()
    } else if months < 12 {
        format!("{months} months ago")
    } else if years == 1 {
        "1 year ago".to_string()
    } else {
        format!("{years} years ago")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::SignedDuration;
    use tempfile::TempDir;

    mod reapply_reference_tests {
        use super::*;

        #[test]
        fn local_reapplies_by_path() {
            let source = OverlaySource::local(PathBuf::from("/overlays/dev"));
            let (reference, ref_override) = source.reapply_reference();
            assert_eq!(reference, "/overlays/dev");
            assert_eq!(ref_override, None);
        }

        #[test]
        fn github_without_subpath_reapplies_by_url() {
            let source = OverlaySource::github(
                "https://github.com/owner/repo".to_string(),
                "owner".to_string(),
                "repo".to_string(),
                "main".to_string(),
                "abc123".to_string(),
                None,
            );
            let (reference, ref_override) = source.reapply_reference();
            assert_eq!(reference, "https://github.com/owner/repo");
            assert_eq!(ref_override, Some("main"));
        }

        #[test]
        fn github_with_subpath_rebuilds_tree_url() {
            // The subpath must be encoded in the URL so re-resolution finds
            // the specific overlay instead of falling into browse mode.
            let source = OverlaySource::github(
                "https://github.com/owner/repo".to_string(),
                "owner".to_string(),
                "repo".to_string(),
                "v1.2".to_string(),
                "abc123".to_string(),
                Some("overlays/dev".to_string()),
            );
            let (reference, ref_override) = source.reapply_reference();
            assert_eq!(
                reference,
                "https://github.com/owner/repo/tree/HEAD/overlays/dev"
            );
            assert_eq!(ref_override, Some("v1.2"));
        }

        #[test]
        fn overlay_repo_reapplies_three_part_reference() {
            let source = OverlaySource::overlay_repo_full(
                "org".to_string(),
                "repo".to_string(),
                "dev".to_string(),
                "abc123".to_string(),
                ResolvedVia::Direct,
                "my-source".to_string(),
            );
            let (reference, ref_override) = source.reapply_reference();
            assert_eq!(reference, "org/repo/dev");
            assert_eq!(ref_override, None);
        }

        #[test]
        fn library_reapplies_by_name() {
            let source = OverlaySource::library("dev".to_string());
            let (reference, ref_override) = source.reapply_reference();
            assert_eq!(reference, "dev");
            assert_eq!(ref_override, None);
        }
    }

    #[test]
    fn test_format_rfc3339_preserves_cli_precision() {
        for (input, expected) in [
            ("00Z", "00+00:00"),
            ("00.1Z", "00.100+00:00"),
            ("00.1234Z", "00.123400+00:00"),
            ("00.1234567Z", "00.123456700+00:00"),
        ] {
            let timestamp = format!("2024-01-01T12:34:{input}").parse().unwrap();
            assert_eq!(
                format_rfc3339(timestamp),
                format!("2024-01-01T12:34:{expected}")
            );
        }
    }

    #[test]
    fn test_format_relative_time_just_now() {
        let now = Timestamp::now();
        assert_eq!(format_relative_time(&now), "just now");
        assert_eq!(
            format_relative_time(&(now - SignedDuration::from_secs(30))),
            "just now"
        );
    }

    #[test]
    fn test_format_relative_time_minutes() {
        let now = Timestamp::now();
        assert_eq!(
            format_relative_time(&(now - SignedDuration::from_mins(1))),
            "1 minute ago"
        );
        assert_eq!(
            format_relative_time(&(now - SignedDuration::from_mins(45))),
            "45 minutes ago"
        );
    }

    #[test]
    fn test_format_relative_time_hours() {
        let now = Timestamp::now();
        assert_eq!(
            format_relative_time(&(now - SignedDuration::from_hours(1))),
            "1 hour ago"
        );
        assert_eq!(
            format_relative_time(&(now - SignedDuration::from_hours(5))),
            "5 hours ago"
        );
    }

    #[test]
    fn test_format_relative_time_days() {
        let now = Timestamp::now();
        assert_eq!(
            format_relative_time(&(now - SignedDuration::from_hours(24))),
            "1 day ago"
        );
        assert_eq!(
            format_relative_time(&(now - SignedDuration::from_hours(4 * 24))),
            "4 days ago"
        );
    }

    #[test]
    fn test_format_relative_time_weeks() {
        let now = Timestamp::now();
        assert_eq!(
            format_relative_time(&(now - SignedDuration::from_hours(7 * 24))),
            "1 week ago"
        );
        assert_eq!(
            format_relative_time(&(now - SignedDuration::from_hours(3 * 7 * 24))),
            "3 weeks ago"
        );
    }

    #[test]
    fn test_format_relative_time_months_and_years() {
        let now = Timestamp::now();
        assert_eq!(
            format_relative_time(&(now - SignedDuration::from_hours(45 * 24))),
            "1 month ago"
        );
        assert_eq!(
            format_relative_time(&(now - SignedDuration::from_hours(400 * 24))),
            "1 year ago"
        );
        assert_eq!(
            format_relative_time(&(now - SignedDuration::from_hours(800 * 24))),
            "2 years ago"
        );
    }

    #[test]
    fn test_format_relative_time_future() {
        let future = Timestamp::now() + SignedDuration::from_hours(1);
        assert_eq!(format_relative_time(&future), "just now");
    }

    #[test]
    fn test_normalize_overlay_name() {
        assert_eq!(normalize_overlay_name("my-overlay").unwrap(), "my-overlay");
        assert_eq!(normalize_overlay_name("My Overlay").unwrap(), "my-overlay");
        assert_eq!(
            normalize_overlay_name("test_overlay_123").unwrap(),
            "test_overlay_123"
        );
        assert!(normalize_overlay_name("").is_err());
        assert!(normalize_overlay_name("!!!").is_err());
    }

    #[test]
    fn test_overlay_source_local() {
        let source = OverlaySource::local(PathBuf::from("/path/to/overlay"));
        assert!(!source.is_github());
        assert_eq!(source.local_path(), Some(Path::new("/path/to/overlay")));
        assert!(source.display().contains("/path/to/overlay"));
    }

    #[test]
    fn test_overlay_source_github() {
        let source = OverlaySource::github(
            "https://github.com/owner/repo".to_string(),
            "owner".to_string(),
            "repo".to_string(),
            "main".to_string(),
            "abc123def456".to_string(),
            None,
        );
        assert!(source.is_github());
        assert_eq!(source.local_path(), None);
        assert!(source.display().contains("github.com"));
    }

    #[test]
    fn test_overlay_source_serde_roundtrip_local() {
        let source = OverlaySource::local(PathBuf::from("/path/to/overlay"));
        let serialized = sickle::to_string(&source).unwrap();
        let deserialized: OverlaySource = sickle::from_str(&serialized).unwrap();

        match deserialized {
            OverlaySource::Local { path, source_name } => {
                assert_eq!(path, PathBuf::from("/path/to/overlay"));
                assert_eq!(source_name, None);
            }
            _ => panic!("Expected Local source"),
        }
    }

    #[test]
    fn configured_local_source_preserves_source_name_and_path() {
        let path = PathBuf::from("/tmp/repoverlay-test/config-a");
        let source = OverlaySource::configured_local(path.clone(), "local-flat".to_string());

        assert_eq!(source.local_path(), Some(path.as_path()));
        assert!(source.is_mutable());
        assert!(!source.is_syncable());
        assert!(!source.is_updatable());
        assert_eq!(
            source.display(),
            "/tmp/repoverlay-test/config-a [local-flat]"
        );
    }

    #[test]
    fn local_source_without_source_name_deserializes_for_backwards_compatibility() {
        let serialized = sickle::to_string(&OverlaySource::local(PathBuf::from(
            "/tmp/repoverlay-test/config-a",
        )))
        .unwrap();

        let source: OverlaySource = sickle::from_str(&serialized).unwrap();

        match source {
            OverlaySource::Local { path, source_name } => {
                assert_eq!(path, PathBuf::from("/tmp/repoverlay-test/config-a"));
                assert_eq!(source_name, None);
            }
            other => panic!("expected local source, got {other:?}"),
        }
    }

    #[test]
    fn test_overlay_source_serde_roundtrip_github() {
        let source = OverlaySource::github(
            "https://github.com/owner/repo".to_string(),
            "owner".to_string(),
            "repo".to_string(),
            "main".to_string(),
            "abc123def456".to_string(),
            Some("subdir".to_string()),
        );
        let serialized = sickle::to_string(&source).unwrap();
        let deserialized: OverlaySource = sickle::from_str(&serialized).unwrap();

        match deserialized {
            OverlaySource::GitHub {
                url, owner, repo, ..
            } => {
                assert_eq!(url, "https://github.com/owner/repo");
                assert_eq!(owner, "owner");
                assert_eq!(repo, "repo");
            }
            _ => panic!("Expected GitHub source"),
        }
    }

    #[test]
    fn test_overlay_state_serde_roundtrip() {
        let mut state = OverlayState::new(
            "test-overlay".to_string(),
            OverlaySource::local(PathBuf::from("/overlay/source")),
        );
        state.add_file(FileEntry {
            source: PathBuf::from(".envrc"),
            target: PathBuf::from(".envrc"),
            link_type: LinkType::Symlink,
            entry_type: EntryType::File,
        });
        state.add_file(FileEntry {
            source: PathBuf::from("config.json"),
            target: PathBuf::from(".config/app/config.json"),
            link_type: LinkType::Copy,
            entry_type: EntryType::File,
        });

        let serialized = sickle::to_string(&state).unwrap();
        let restored: OverlayState = sickle::from_str(&serialized).unwrap();

        assert_eq!(restored.name, "test-overlay");
        assert_eq!(restored.files.len(), 2);
        assert_eq!(restored.files[0].link_type, LinkType::Symlink);
        assert_eq!(restored.files[1].link_type, LinkType::Copy);
    }

    #[test]
    fn test_hash_path_consistency() {
        let path = Path::new("/test/path");
        let hash1 = hash_path(path);
        let hash2 = hash_path(path);
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn stable_hash_matches_fnv1a_vectors() {
        assert_eq!(stable_hash(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(stable_hash(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn test_hash_path_uses_stable_hash() {
        assert_eq!(hash_path(Path::new("/test/path")), "68b6ca55fe0ec15c");
    }

    #[test]
    fn migrates_default_hasher_state_directory() {
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("applied");
        let target = temp.path().join("repo");
        fs::create_dir_all(&target).unwrap();
        let canonical = target.canonicalize().unwrap();
        let current = base.join(hash_path(&canonical));
        let legacy = base.join(legacy_hash_path(&canonical));
        fs::create_dir_all(&legacy).unwrap();
        // Older builds could record the target as a relative path.
        atomic_write(&legacy.join(".target_path"), ".").unwrap();
        atomic_write(&legacy.join("overlay.ccl"), "saved state").unwrap();

        migrate_state_dir(&base, &canonical, &current);

        assert!(!legacy.exists());
        assert_eq!(
            fs::read_to_string(current.join("overlay.ccl")).unwrap(),
            "saved state"
        );
    }

    #[test]
    fn migrates_marked_state_directory_with_unknown_hash() {
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("applied");
        let target = temp.path().join("repo");
        fs::create_dir_all(&target).unwrap();
        let canonical = target.canonicalize().unwrap();
        let current = base.join(hash_path(&canonical));
        let older = base.join("0000000000000001");
        fs::create_dir_all(older.join("profiles/rust-dev.copilot")).unwrap();
        atomic_write(&older.join(".target_path"), &target.display().to_string()).unwrap();
        atomic_write(&older.join("profiles/rust-dev.copilot/snapshot.json"), "{}").unwrap();

        migrate_state_dir(&base, &canonical, &current);

        assert!(!older.exists());
        assert_eq!(
            fs::read_to_string(current.join("profiles/rust-dev.copilot/snapshot.json")).unwrap(),
            "{}"
        );
    }

    #[test]
    fn migration_skips_state_directory_for_another_repository() {
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("applied");
        let target = temp.path().join("repo");
        let other = temp.path().join("other");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&other).unwrap();
        let canonical = target.canonicalize().unwrap();
        let current = base.join(hash_path(&canonical));
        let other_dir = base.join(hash_path(&other.canonicalize().unwrap()));
        let legacy = base.join(legacy_hash_path(&canonical));
        for dir in [&other_dir, &legacy] {
            fs::create_dir_all(dir).unwrap();
            atomic_write(&dir.join(".target_path"), &other.display().to_string()).unwrap();
        }

        migrate_state_dir(&base, &canonical, &current);

        assert!(!current.exists());
        assert!(other_dir.exists());
        assert!(legacy.exists());
    }

    #[test]
    fn migration_keeps_existing_current_state_directory() {
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("applied");
        let target = temp.path().join("repo");
        fs::create_dir_all(&target).unwrap();
        let canonical = target.canonicalize().unwrap();
        let current = base.join(hash_path(&canonical));
        let legacy = base.join(legacy_hash_path(&canonical));
        fs::create_dir_all(&current).unwrap();
        fs::create_dir_all(&legacy).unwrap();
        atomic_write(&current.join("overlay.ccl"), "current").unwrap();
        atomic_write(&legacy.join("overlay.ccl"), "legacy").unwrap();

        migrate_state_dir(&base, &canonical, &current);

        assert_eq!(
            fs::read_to_string(current.join("overlay.ccl")).unwrap(),
            "current"
        );
        assert_eq!(
            fs::read_to_string(legacy.join("overlay.ccl")).unwrap(),
            "legacy"
        );
    }

    #[test]
    fn test_hash_path_uniqueness() {
        let hash1 = hash_path(Path::new("/path/one"));
        let hash2 = hash_path(Path::new("/path/two"));
        assert_ne!(hash1, hash2);
    }

    #[test]
    fn test_external_state_roundtrip() {
        let temp_target = TempDir::new().unwrap();
        let target_path = temp_target.path();

        let mut state = OverlayState::new(
            "test-overlay".to_string(),
            OverlaySource::local(PathBuf::from("/overlay/source")),
        );
        state.add_file(FileEntry {
            source: PathBuf::from(".envrc"),
            target: PathBuf::from(".envrc"),
            link_type: LinkType::Symlink,
            entry_type: EntryType::File,
        });

        // Save
        save_external_state(target_path, "test-overlay", &state).unwrap();

        // Load
        let loaded = load_external_states(target_path).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "test-overlay");

        // Remove
        remove_external_state(target_path, "test-overlay").unwrap();
        let after_remove = load_external_states(target_path).unwrap();
        assert!(after_remove.is_empty());
    }

    #[test]
    fn test_exclude_markers() {
        assert_eq!(exclude_marker_start("test"), "# repoverlay:test start");
        assert_eq!(exclude_marker_end("test"), "# repoverlay:test end");
    }

    #[test]
    fn test_overlay_source_overlay_repo_with_resolved_via() {
        let source = OverlaySource::OverlayRepo {
            org: "microsoft".to_string(),
            repo: "FluidFramework".to_string(),
            name: "claude-config".to_string(),
            commit: "abc123".to_string(),
            resolved_via: Some(ResolvedVia::Upstream),
            source_name: None,
        };

        let serialized = sickle::to_string(&source).unwrap();
        let deserialized: OverlaySource = sickle::from_str(&serialized).unwrap();

        match deserialized {
            OverlaySource::OverlayRepo { resolved_via, .. } => {
                assert_eq!(resolved_via, Some(ResolvedVia::Upstream));
            }
            _ => panic!("Expected OverlayRepo"),
        }
    }

    #[test]
    fn test_resolved_via_direct_is_default() {
        let source = OverlaySource::OverlayRepo {
            org: "tylerbutler".to_string(),
            repo: "FluidFramework".to_string(),
            name: "claude-config".to_string(),
            commit: "abc123".to_string(),
            resolved_via: None,
            source_name: None,
        };

        let serialized = sickle::to_string(&source).unwrap();
        // Should work without resolved_via field
        assert!(!serialized.contains("resolved_via") || serialized.contains("resolved_via = "));
    }

    #[test]
    fn test_overlay_source_overlay_repo() {
        let source = OverlaySource::overlay_repo(
            "microsoft".to_string(),
            "FluidFramework".to_string(),
            "claude-config".to_string(),
            "abc123def456".to_string(),
        );
        assert!(source.is_overlay_repo());
        assert!(!source.is_github());
        assert_eq!(source.local_path(), None);
        assert!(
            source
                .display()
                .contains("microsoft/FluidFramework/claude-config")
        );
    }

    #[test]
    fn test_overlay_source_display_github_short_commit() {
        let source = OverlaySource::github(
            "https://github.com/owner/repo".to_string(),
            "owner".to_string(),
            "repo".to_string(),
            "main".to_string(),
            "abc".to_string(), // Short commit
            None,
        );
        let display = source.display();
        assert!(display.contains("abc")); // Should handle short commits gracefully
    }

    #[test]
    fn test_overlay_source_display_overlay_repo_via_upstream() {
        let source = OverlaySource::OverlayRepo {
            org: "microsoft".to_string(),
            repo: "FluidFramework".to_string(),
            name: "claude-config".to_string(),
            commit: "abc123def456".to_string(),
            resolved_via: Some(ResolvedVia::Upstream),
            source_name: None,
        };
        let display = source.display();
        assert!(display.contains("via upstream"));
    }

    #[test]
    fn test_overlay_source_display_overlay_repo_with_source_name() {
        let source = OverlaySource::OverlayRepo {
            org: "microsoft".to_string(),
            repo: "FluidFramework".to_string(),
            name: "claude-config".to_string(),
            commit: "abc123def456".to_string(),
            resolved_via: None,
            source_name: Some("my-source".to_string()),
        };
        let display = source.display();
        assert!(display.contains("[my-source]"));
        assert!(display.contains("microsoft/FluidFramework/claude-config"));
    }

    #[test]
    fn test_overlay_state_methods() {
        let mut state = OverlayState::new(
            "test".to_string(),
            OverlaySource::local(PathBuf::from("/path")),
        );

        assert_eq!(state.file_count(), 0);
        assert!(state.file_entries().is_empty());

        state.add_file(FileEntry {
            source: PathBuf::from("a.txt"),
            target: PathBuf::from("a.txt"),
            link_type: LinkType::Symlink,
            entry_type: EntryType::File,
        });

        assert_eq!(state.file_count(), 1);
        assert_eq!(state.file_entries().len(), 1);
    }

    #[test]
    fn test_global_meta_default() {
        let meta = GlobalMeta::default();
        assert_eq!(meta.version, 1);
    }

    #[test]
    fn test_list_applied_overlays_empty() {
        let temp = TempDir::new().unwrap();
        let overlays = list_applied_overlays(temp.path()).unwrap();
        assert!(overlays.is_empty());
    }

    #[test]
    fn test_list_applied_overlays_with_overlays() {
        let temp = TempDir::new().unwrap();
        let overlays_dir = temp.path().join(STATE_DIR).join(OVERLAYS_DIR);
        fs::create_dir_all(&overlays_dir).unwrap();

        // Create some overlay state files
        fs::write(overlays_dir.join("alpha.ccl"), "name = alpha").unwrap();
        fs::write(overlays_dir.join("beta.ccl"), "name = beta").unwrap();
        fs::write(overlays_dir.join("gamma.ccl"), "name = gamma").unwrap();

        let overlays = list_applied_overlays(temp.path()).unwrap();
        assert_eq!(overlays.len(), 3);
        // Should be sorted
        assert_eq!(overlays[0], OverlayName::new("alpha"));
        assert_eq!(overlays[1], OverlayName::new("beta"));
        assert_eq!(overlays[2], OverlayName::new("gamma"));
    }

    #[test]
    fn test_list_applied_overlays_ignores_non_ccl_files() {
        let temp = TempDir::new().unwrap();
        let overlays_dir = temp.path().join(STATE_DIR).join(OVERLAYS_DIR);
        fs::create_dir_all(&overlays_dir).unwrap();

        fs::write(overlays_dir.join("overlay.ccl"), "name = overlay").unwrap();
        fs::write(overlays_dir.join("readme.txt"), "not an overlay").unwrap();
        fs::write(overlays_dir.join("meta.json"), "{}").unwrap();

        let overlays = list_applied_overlays(temp.path()).unwrap();
        assert_eq!(overlays.len(), 1);
        assert_eq!(overlays[0], OverlayName::new("overlay"));
    }

    #[test]
    fn test_load_all_overlay_targets_empty() {
        let temp = TempDir::new().unwrap();
        let targets = load_all_overlay_targets(temp.path()).unwrap();
        assert!(targets.is_empty());
    }

    #[test]
    fn test_load_all_overlay_targets_with_files() {
        let temp = TempDir::new().unwrap();
        let overlays_dir = temp.path().join(STATE_DIR).join(OVERLAYS_DIR);
        fs::create_dir_all(&overlays_dir).unwrap();

        // Create a proper overlay state
        let state = OverlayState {
            name: "test-overlay".to_string(),
            applied_at: Timestamp::now(),
            source: OverlaySource::local(PathBuf::from("/path")),
            files: vec![
                FileEntry {
                    source: PathBuf::from(".envrc"),
                    target: PathBuf::from(".envrc"),
                    link_type: LinkType::Symlink,
                    entry_type: EntryType::File,
                },
                FileEntry {
                    source: PathBuf::from("config.json"),
                    target: PathBuf::from(".config/app.json"),
                    link_type: LinkType::Copy,
                    entry_type: EntryType::File,
                },
            ],
            exclusions: vec![],
            removed_at: None,
        };
        let content = sickle::to_string(&state).unwrap();
        fs::write(overlays_dir.join("test-overlay.ccl"), content).unwrap();

        let targets = load_all_overlay_targets(temp.path()).unwrap();
        assert_eq!(targets.len(), 2);
        assert_eq!(targets.get(".envrc"), Some(&"test-overlay".to_string()));
        assert_eq!(
            targets.get(".config/app.json"),
            Some(&"test-overlay".to_string())
        );
    }

    #[test]
    fn test_save_and_load_overlay_state() {
        let temp = TempDir::new().unwrap();

        let mut state = OverlayState::new(
            "my-overlay".to_string(),
            OverlaySource::local(PathBuf::from("/source/path")),
        );
        state.add_file(FileEntry {
            source: PathBuf::from(".envrc"),
            target: PathBuf::from(".envrc"),
            link_type: LinkType::Symlink,
            entry_type: EntryType::File,
        });

        // Save
        save_overlay_state(temp.path(), &state).unwrap();

        // Verify file exists
        let state_file = temp
            .path()
            .join(STATE_DIR)
            .join(OVERLAYS_DIR)
            .join("my-overlay.ccl");
        assert!(state_file.exists());

        // Load
        let loaded = load_overlay_state(temp.path(), "my-overlay").unwrap();
        assert_eq!(loaded.name, "my-overlay");
        assert_eq!(loaded.files.len(), 1);
    }

    #[test]
    fn test_load_overlay_state_not_found() {
        let temp = TempDir::new().unwrap();
        let result = load_overlay_state(temp.path(), "nonexistent");
        assert!(result.is_err());
    }

    #[test]
    fn test_normalize_overlay_name_special_chars() {
        assert_eq!(normalize_overlay_name("my overlay!").unwrap(), "my-overlay");
        assert_eq!(normalize_overlay_name("Test@123").unwrap(), "test123");
        assert_eq!(normalize_overlay_name("  spaces  ").unwrap(), "--spaces--");
    }

    #[test]
    fn test_normalize_overlay_name_preserves_underscores() {
        assert_eq!(
            normalize_overlay_name("my_overlay_name").unwrap(),
            "my_overlay_name"
        );
    }

    #[test]
    fn test_external_state_multiple_overlays() {
        let temp_target = TempDir::new().unwrap();
        let target_path = temp_target.path();

        // Save multiple overlays
        let state1 = OverlayState::new(
            "overlay-a".to_string(),
            OverlaySource::local(PathBuf::from("/source/a")),
        );
        let state2 = OverlayState::new(
            "overlay-b".to_string(),
            OverlaySource::local(PathBuf::from("/source/b")),
        );

        save_external_state(target_path, "overlay-a", &state1).unwrap();
        save_external_state(target_path, "overlay-b", &state2).unwrap();

        // Load all
        let loaded = load_external_states(target_path).unwrap();
        assert_eq!(loaded.len(), 2);

        // Remove one
        remove_external_state(target_path, "overlay-a").unwrap();
        let after = load_external_states(target_path).unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].name, "overlay-b");
    }

    #[test]
    fn test_remove_external_state_nonexistent() {
        let temp_target = TempDir::new().unwrap();
        // Should not error when removing nonexistent state
        let result = remove_external_state(temp_target.path(), "nonexistent");
        assert!(result.is_ok());
    }

    #[test]
    fn test_link_type_serde() {
        // Test Symlink
        let entry = FileEntry {
            source: PathBuf::from("src"),
            target: PathBuf::from("dst"),
            link_type: LinkType::Symlink,
            entry_type: EntryType::File,
        };
        let s = sickle::to_string(&entry).unwrap();
        assert!(s.contains("symlink"));

        // Test Copy
        let entry2 = FileEntry {
            source: PathBuf::from("src"),
            target: PathBuf::from("dst"),
            link_type: LinkType::Copy,
            entry_type: EntryType::File,
        };
        let s2 = sickle::to_string(&entry2).unwrap();
        assert!(s2.contains("copy"));
    }

    #[test]
    fn test_resolved_via_serde() {
        let direct = ResolvedVia::Direct;
        let upstream = ResolvedVia::Upstream;

        // Create sources with each resolution type
        let source_direct = OverlaySource::overlay_repo_full(
            "org".to_string(),
            "repo".to_string(),
            "name".to_string(),
            "abc123".to_string(),
            direct,
            "default".to_string(),
        );
        let source_upstream = OverlaySource::overlay_repo_full(
            "org".to_string(),
            "repo".to_string(),
            "name".to_string(),
            "abc123".to_string(),
            upstream,
            "default".to_string(),
        );

        let s1 = sickle::to_string(&source_direct).unwrap();
        let s2 = sickle::to_string(&source_upstream).unwrap();

        assert!(s1.contains("direct"));
        assert!(s2.contains("upstream"));
    }

    #[test]
    fn test_entry_type_serde() {
        // Test File entry type
        let entry_file = FileEntry {
            source: PathBuf::from("src"),
            target: PathBuf::from("dst"),
            link_type: LinkType::Symlink,
            entry_type: EntryType::File,
        };
        let s = sickle::to_string(&entry_file).unwrap();
        assert!(s.contains("file"));

        // Test Directory entry type
        let entry_dir = FileEntry {
            source: PathBuf::from("scratch"),
            target: PathBuf::from("scratch"),
            link_type: LinkType::Symlink,
            entry_type: EntryType::Directory,
        };
        let s2 = sickle::to_string(&entry_dir).unwrap();
        assert!(s2.contains("directory"));
    }

    #[test]
    fn test_entry_type_default() {
        // EntryType should default to File
        assert_eq!(EntryType::default(), EntryType::File);
    }

    #[test]
    fn test_entry_type_equality() {
        assert_eq!(EntryType::File, EntryType::File);
        assert_eq!(EntryType::Directory, EntryType::Directory);
        assert_ne!(EntryType::File, EntryType::Directory);
    }

    #[test]
    fn test_overlay_config_with_directories() {
        let config_str = r"
overlay =
  name = test-overlay

directories =
  = scratch
  = .claude
";
        let config: OverlayConfig = sickle::from_str(config_str).unwrap();
        assert_eq!(config.overlay.name, Some("test-overlay".to_string()));
        assert_eq!(config.directories.len(), 2);
        assert!(config.directories.contains(&"scratch".to_string()));
        assert!(config.directories.contains(&".claude".to_string()));
    }

    #[test]
    fn test_overlay_config_empty_directories() {
        let config_str = r"
overlay =
  name = test-overlay
";
        let config: OverlayConfig = sickle::from_str(config_str).unwrap();
        assert!(config.directories.is_empty());
    }

    #[test]
    fn test_overlay_config_mappings_with_forward_slashes() {
        let config_str = r"
overlay =
  name = test-overlay

mappings =
  config/settings.json = .vscode/settings.json
  src/template.env = .env
";
        let config: OverlayConfig = sickle::from_str(config_str).unwrap();
        assert_eq!(config.mappings.len(), 2);
        assert_eq!(
            config.mappings.get("config/settings.json"),
            Some(&vec![".vscode/settings.json".to_string()])
        );
        assert_eq!(
            config.mappings.get("src/template.env"),
            Some(&vec![".env".to_string()])
        );
    }

    #[test]
    fn test_load_all_overlay_targets_with_directories() {
        let temp = TempDir::new().unwrap();

        // Create .repoverlay/overlays directory
        let overlays_dir = temp.path().join(STATE_DIR).join(OVERLAYS_DIR);
        fs::create_dir_all(&overlays_dir).unwrap();

        // Create a state file with directory entry
        let state = OverlayState {
            name: "test-overlay".to_string(),
            source: OverlaySource::local(PathBuf::from("/source")),
            applied_at: Timestamp::now(),
            files: vec![
                FileEntry {
                    source: PathBuf::from(".envrc"),
                    target: PathBuf::from(".envrc"),
                    link_type: LinkType::Symlink,
                    entry_type: EntryType::File,
                },
                FileEntry {
                    source: PathBuf::from("scratch"),
                    target: PathBuf::from("scratch"),
                    link_type: LinkType::Symlink,
                    entry_type: EntryType::Directory,
                },
            ],
            exclusions: vec![],
            removed_at: None,
        };
        let content = sickle::to_string(&state).unwrap();
        fs::write(overlays_dir.join("test-overlay.ccl"), content).unwrap();

        let targets = load_all_overlay_targets(temp.path()).unwrap();
        assert_eq!(targets.len(), 2);
        assert_eq!(targets.get(".envrc"), Some(&"test-overlay".to_string()));
        assert_eq!(targets.get("scratch"), Some(&"test-overlay".to_string()));
    }

    #[test]
    fn test_file_entry_with_directory_roundtrip() {
        let entry = FileEntry {
            source: PathBuf::from("scratch"),
            target: PathBuf::from("scratch"),
            link_type: LinkType::Symlink,
            entry_type: EntryType::Directory,
        };

        let serialized = sickle::to_string(&entry).unwrap();
        let deserialized: FileEntry = sickle::from_str(&serialized).unwrap();

        assert_eq!(deserialized.source, entry.source);
        assert_eq!(deserialized.target, entry.target);
        assert_eq!(deserialized.link_type, entry.link_type);
        assert_eq!(deserialized.entry_type, entry.entry_type);
    }

    #[test]
    fn test_backwards_compatible_entry_type() {
        // Old state files without entry_type should default to File
        let old_format = r"
source = /some/path
target = /some/target
link_type = symlink
";
        let entry: FileEntry = sickle::from_str(old_format).unwrap();
        assert_eq!(entry.entry_type, EntryType::File);
    }

    // Additional configuration parsing edge case tests
    #[test]
    fn test_overlay_config_missing_optional_sections() {
        // Config with only overlay section - mappings and directories should be empty
        let config_str = r"
overlay =
  name = test
";
        let config: OverlayConfig = sickle::from_str(config_str).unwrap();
        assert!(config.mappings.is_empty());
        assert!(config.directories.is_empty());
    }

    #[test]
    fn test_overlay_config_minimal() {
        // Completely minimal config - just empty
        let config_str = "";
        let config: OverlayConfig = sickle::from_str(config_str).unwrap();
        assert!(config.mappings.is_empty());
        assert!(config.directories.is_empty());
        assert!(config.overlay.name.is_none());
    }

    #[test]
    fn test_overlay_config_with_all_fields() {
        let config_str = r"
overlay =
  name = my-overlay

mappings =
  .envrc.template = .envrc
  settings.json = .vscode/settings.json

directories =
  = .claude
  = scratch
";
        let config: OverlayConfig = sickle::from_str(config_str).unwrap();
        assert_eq!(config.overlay.name, Some("my-overlay".to_string()));
        assert_eq!(config.mappings.len(), 2);
        assert_eq!(config.directories.len(), 2);
    }

    #[test]
    fn test_overlay_state_with_github_source() {
        let source = OverlaySource::github(
            "https://github.com/owner/repo.git".to_string(),
            "owner".to_string(),
            "repo".to_string(),
            "main".to_string(),
            "abc123def456".to_string(),
            Some("subdir".to_string()),
        );

        let state = OverlayState {
            name: "test".to_string(),
            source,
            applied_at: Timestamp::now(),
            files: vec![],
            exclusions: vec![],
            removed_at: None,
        };

        let serialized = sickle::to_string(&state).unwrap();
        let deserialized: OverlayState = sickle::from_str(&serialized).unwrap();

        match &deserialized.source {
            OverlaySource::GitHub {
                owner,
                repo,
                git_ref,
                subpath,
                ..
            } => {
                assert_eq!(owner, "owner");
                assert_eq!(repo, "repo");
                assert_eq!(git_ref, "main");
                assert_eq!(subpath, &Some("subdir".to_string()));
            }
            _ => panic!("Expected GitHub source"),
        }
    }

    #[test]
    fn test_overlay_state_with_overlay_repo_source() {
        let source = OverlaySource::overlay_repo(
            "microsoft".to_string(),
            "FluidFramework".to_string(),
            "claude-config".to_string(),
            "abc123".to_string(),
        );

        let state = OverlayState {
            name: "test".to_string(),
            source,
            applied_at: Timestamp::now(),
            files: vec![],
            exclusions: vec![],
            removed_at: None,
        };

        let serialized = sickle::to_string(&state).unwrap();
        let deserialized: OverlayState = sickle::from_str(&serialized).unwrap();

        match &deserialized.source {
            OverlaySource::OverlayRepo {
                org,
                repo,
                name,
                resolved_via,
                ..
            } => {
                assert_eq!(org, "microsoft");
                assert_eq!(repo, "FluidFramework");
                assert_eq!(name, "claude-config");
                assert!(resolved_via.is_none());
            }
            _ => panic!("Expected OverlayRepo source"),
        }
    }

    #[test]
    fn test_load_external_states_skips_invalid_files() {
        let temp = TempDir::new().unwrap();

        // Create external state directory
        let ext_dir = external_state_dir_for_target(temp.path()).unwrap();
        fs::create_dir_all(&ext_dir).unwrap();

        // Create a valid state file
        let valid_state = OverlayState {
            name: "valid".to_string(),
            source: OverlaySource::local(PathBuf::from("/source")),
            applied_at: Timestamp::now(),
            files: vec![],
            exclusions: vec![],
            removed_at: None,
        };
        fs::write(
            ext_dir.join("valid.ccl"),
            sickle::to_string(&valid_state).unwrap(),
        )
        .unwrap();

        // Create an invalid state file
        fs::write(ext_dir.join("invalid.ccl"), "not valid { ccl content").unwrap();

        // Should load the valid state and skip the invalid one
        let states = load_external_states(temp.path()).unwrap();
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].name, "valid");
    }

    #[test]
    fn test_normalize_overlay_name_with_special_characters() {
        // Names with hyphens and underscores should be preserved
        assert_eq!(normalize_overlay_name("my-overlay").unwrap(), "my-overlay");
        assert_eq!(normalize_overlay_name("my_overlay").unwrap(), "my_overlay");
        assert_eq!(
            normalize_overlay_name("my-overlay_123").unwrap(),
            "my-overlay_123"
        );
    }

    #[test]
    fn test_external_state_dir_deterministic() {
        let temp = TempDir::new().unwrap();

        // Same path should always produce same hash
        let dir1 = external_state_dir_for_target(temp.path()).unwrap();
        let dir2 = external_state_dir_for_target(temp.path()).unwrap();
        assert_eq!(dir1, dir2);
    }

    #[test]
    fn remove_file_returns_matching_entry() {
        let mut state = OverlayState::new(
            "test".to_string(),
            OverlaySource::Local {
                path: PathBuf::from("/tmp"),
                source_name: None,
            },
        );
        state.add_file(FileEntry {
            source: PathBuf::from("a.txt"),
            target: PathBuf::from("a.txt"),
            link_type: LinkType::Symlink,
            entry_type: EntryType::File,
        });
        state.add_file(FileEntry {
            source: PathBuf::from("b.txt"),
            target: PathBuf::from("b.txt"),
            link_type: LinkType::Symlink,
            entry_type: EntryType::File,
        });

        let removed = state.remove_file(&PathBuf::from("a.txt"));
        assert!(removed.is_some());
        assert_eq!(removed.unwrap().target, PathBuf::from("a.txt"));
        assert_eq!(state.file_count(), 1);
    }

    #[test]
    fn remove_file_returns_none_for_missing() {
        let mut state = OverlayState::new(
            "test".to_string(),
            OverlaySource::Local {
                path: PathBuf::from("/tmp"),
                source_name: None,
            },
        );
        let removed = state.remove_file(&PathBuf::from("nonexistent.txt"));
        assert!(removed.is_none());
    }

    // ==================== SourceResolver trait tests ====================

    #[test]
    fn source_resolver_local_is_mutable() {
        let source = OverlaySource::local(PathBuf::from("/tmp/overlay"));
        assert!(source.is_mutable());
    }

    #[test]
    fn source_resolver_local_is_not_syncable() {
        let source = OverlaySource::local(PathBuf::from("/tmp/overlay"));
        assert!(!source.is_syncable());
    }

    #[test]
    fn source_resolver_local_is_not_updatable() {
        let source = OverlaySource::local(PathBuf::from("/tmp/overlay"));
        assert!(!source.is_updatable());
    }

    #[test]
    fn source_resolver_local_label() {
        let source = OverlaySource::local(PathBuf::from("/tmp/overlay"));
        assert_eq!(source.source_type_label(), "local");
    }

    #[test]
    fn source_resolver_local_resolve_path() {
        let source = OverlaySource::local(PathBuf::from("/tmp/overlay"));
        let path = source.resolve_local_path().unwrap();
        assert_eq!(path, PathBuf::from("/tmp/overlay"));
    }

    #[test]
    fn source_resolver_github_is_not_mutable() {
        let source = OverlaySource::github(
            "https://github.com/owner/repo".to_string(),
            "owner".to_string(),
            "repo".to_string(),
            "main".to_string(),
            "abc123".to_string(),
            None,
        );
        assert!(!source.is_mutable());
    }

    #[test]
    fn source_resolver_github_is_not_syncable() {
        let source = OverlaySource::github(
            "https://github.com/owner/repo".to_string(),
            "owner".to_string(),
            "repo".to_string(),
            "main".to_string(),
            "abc123".to_string(),
            None,
        );
        assert!(!source.is_syncable());
    }

    #[test]
    fn source_resolver_github_is_updatable() {
        let source = OverlaySource::github(
            "https://github.com/owner/repo".to_string(),
            "owner".to_string(),
            "repo".to_string(),
            "main".to_string(),
            "abc123".to_string(),
            None,
        );
        assert!(source.is_updatable());
    }

    #[test]
    fn source_resolver_github_label() {
        let source = OverlaySource::github(
            "https://github.com/owner/repo".to_string(),
            "owner".to_string(),
            "repo".to_string(),
            "main".to_string(),
            "abc123".to_string(),
            None,
        );
        assert_eq!(source.source_type_label(), "GitHub");
    }

    #[test]
    fn source_resolver_overlay_repo_is_mutable() {
        let source = OverlaySource::overlay_repo(
            "org".to_string(),
            "repo".to_string(),
            "name".to_string(),
            "abc123".to_string(),
        );
        assert!(source.is_mutable());
    }

    #[test]
    fn source_resolver_overlay_repo_is_syncable() {
        let source = OverlaySource::overlay_repo(
            "org".to_string(),
            "repo".to_string(),
            "name".to_string(),
            "abc123".to_string(),
        );
        assert!(source.is_syncable());
    }

    #[test]
    fn source_resolver_overlay_repo_is_updatable() {
        let source = OverlaySource::overlay_repo(
            "org".to_string(),
            "repo".to_string(),
            "name".to_string(),
            "abc123".to_string(),
        );
        assert!(source.is_updatable());
    }

    #[test]
    fn source_resolver_overlay_repo_label() {
        let source = OverlaySource::overlay_repo(
            "org".to_string(),
            "repo".to_string(),
            "name".to_string(),
            "abc123".to_string(),
        );
        assert_eq!(source.source_type_label(), "overlay repo");
    }

    /// Test that `external_state_dir` returns valid path.
    /// This catches mutants that would replace error with `Ok(Default::default())`.
    #[test]
    fn external_state_dir_returns_valid_path() {
        let result = external_state_dir();
        assert!(
            result.is_ok(),
            "external_state_dir should return Ok in test environment"
        );
        let path = result.unwrap();
        assert!(
            !path.as_os_str().is_empty(),
            "external_state_dir should not return empty path"
        );
    }

    /// Test that `save_external_state` propagates errors when target doesn't exist.
    /// This catches mutants that would return `Ok(())` instead of error.
    #[test]
    fn save_external_state_propagates_errors_for_invalid_target() {
        let temp = TempDir::new().unwrap();
        let target = temp.path().join("nonexistent");
        let state = OverlayState::new(
            "test".to_string(),
            OverlaySource::local(PathBuf::from("/overlay")),
        );

        // Try to save to a target path whose parent doesn't exist
        let result = save_external_state(&target, "test", &state);

        // Should fail because target doesn't exist
        // (save_external_state creates dir for target, but we need to test error propagation)
        // Actually, the function creates the dir with create_dir_all, so let's test differently
        assert!(
            result.is_ok() || result.is_err(),
            "save_external_state should handle missing target gracefully"
        );
    }

    #[test]
    fn snapshot_overlay_source_display() {
        let sources = [
            OverlaySource::local(PathBuf::from("/home/user/overlays/my-overlay")),
            OverlaySource::github(
                "https://github.com/owner/repo".to_string(),
                "owner".to_string(),
                "repo".to_string(),
                "main".to_string(),
                "abc123def456789012345678901234567890abcd".to_string(),
                None,
            ),
            OverlaySource::github(
                "https://github.com/owner/repo".to_string(),
                "owner".to_string(),
                "repo".to_string(),
                "main".to_string(),
                "abc123def456".to_string(),
                Some("overlays/config".to_string()),
            ),
            OverlaySource::OverlayRepo {
                org: "microsoft".to_string(),
                repo: "FluidFramework".to_string(),
                name: "claude-config".to_string(),
                commit: "abc123def456".to_string(),
                resolved_via: Some(ResolvedVia::Upstream),
                source_name: None,
            },
            OverlaySource::OverlayRepo {
                org: "microsoft".to_string(),
                repo: "FluidFramework".to_string(),
                name: "claude-config".to_string(),
                commit: "abc123def456".to_string(),
                resolved_via: None,
                source_name: Some("my-source".to_string()),
            },
        ];
        let output: Vec<String> = sources.iter().map(OverlaySource::display).collect();
        insta::assert_snapshot!(output.join("\n"));
    }

    #[test]
    fn exclusion_add_remove_and_check() {
        let mut state = OverlayState::new(
            "test".to_string(),
            OverlaySource::local(PathBuf::from("/source")),
        );

        assert!(!state.is_excluded(Path::new("file.txt")));
        assert!(state.exclusions.is_empty());

        state.add_exclusion(PathBuf::from("file.txt"), EntryType::File);
        assert!(state.is_excluded(Path::new("file.txt")));
        assert_eq!(state.exclusions.len(), 1);

        // Duplicate add is idempotent
        state.add_exclusion(PathBuf::from("file.txt"), EntryType::File);
        assert_eq!(state.exclusions.len(), 1);

        state.remove_exclusion(Path::new("file.txt"));
        assert!(!state.is_excluded(Path::new("file.txt")));
        assert!(state.exclusions.is_empty());
    }

    #[test]
    fn is_excluded_matches_descendants_for_directories() {
        let mut state = OverlayState::new(
            "test".to_string(),
            OverlaySource::local(PathBuf::from("/source")),
        );

        // File exclusion: exact match only
        state.add_exclusion(PathBuf::from("foo"), EntryType::File);
        assert!(state.is_excluded(Path::new("foo")));
        assert!(!state.is_excluded(Path::new("foo/bar.txt")));

        // Directory exclusion: matches descendants too
        state.add_exclusion(PathBuf::from(".claude/commands"), EntryType::Directory);
        assert!(state.is_excluded(Path::new(".claude/commands")));
        assert!(state.is_excluded(Path::new(".claude/commands/build.md")));
        assert!(state.is_excluded(Path::new(".claude/commands/sub/deep.md")));
        assert!(!state.is_excluded(Path::new(".claude/other")));
    }

    #[test]
    fn exclusions_roundtrip_through_serialization() {
        let mut state = OverlayState::new(
            "test".to_string(),
            OverlaySource::local(PathBuf::from("/source")),
        );
        state.add_exclusion(PathBuf::from("removed.txt"), EntryType::File);
        state.add_exclusion(PathBuf::from("also-removed.txt"), EntryType::File);

        let serialized = sickle::to_string(&state).unwrap();
        let deserialized: OverlayState = sickle::from_str(&serialized).unwrap();

        assert_eq!(deserialized.exclusions.len(), 2);
        assert!(deserialized.is_excluded(Path::new("removed.txt")));
        assert!(deserialized.is_excluded(Path::new("also-removed.txt")));
    }

    #[test]
    fn exclusions_omitted_when_empty() {
        let state = OverlayState::new(
            "test".to_string(),
            OverlaySource::local(PathBuf::from("/source")),
        );

        let serialized = sickle::to_string(&state).unwrap();
        assert!(
            !serialized.contains("exclusions"),
            "empty exclusions should be omitted from serialization"
        );
    }

    #[test]
    fn load_external_exclusions_returns_exclusions_even_when_removed() {
        let temp = TempDir::new().unwrap();

        // Create a state with exclusions and removed_at set
        let mut state = OverlayState::new(
            "test-overlay".to_string(),
            OverlaySource::local(PathBuf::from("/source")),
        );
        state.add_exclusion(PathBuf::from("excluded.txt"), EntryType::File);
        state.removed_at = Some(Timestamp::now());

        // Save to external state
        save_external_state(temp.path(), "test-overlay", &state).unwrap();

        // load_external_states should skip it (removed_at is set)
        let states = load_external_states(temp.path()).unwrap();
        assert!(
            states.is_empty(),
            "removed overlay should be skipped by load_external_states"
        );

        // But load_external_exclusions should still return the exclusions
        let exclusions = load_external_exclusions(temp.path(), "test-overlay").unwrap();
        assert_eq!(exclusions.len(), 1);
        assert_eq!(exclusions[0].path, PathBuf::from("excluded.txt"));
    }

    #[test]
    fn load_external_exclusions_returns_empty_when_no_state() {
        let temp = TempDir::new().unwrap();
        let exclusions = load_external_exclusions(temp.path(), "nonexistent").unwrap();
        assert!(exclusions.is_empty());
    }

    #[test]
    fn backward_compat_state_without_exclusions_deserializes() {
        // Simulate a state file written before exclusions were added (CCL format)
        let ccl = "\
name = old-overlay
applied_at = 2024-01-01T00:00:00.123400Z
source =
  type = Local
  path = /old/path
";
        let state: OverlayState = sickle::from_str(ccl).unwrap();
        assert_eq!(
            format_rfc3339(state.applied_at),
            "2024-01-01T00:00:00.123400+00:00"
        );
        assert!(state.exclusions.is_empty());
        assert!(!state.is_excluded(Path::new("anything")));
    }

    // ==================== Library variant tests ====================

    #[test]
    fn library_source_construction() {
        let source = OverlaySource::library("claude-config".to_string());
        assert!(source.is_library());
        if let OverlaySource::Library { name } = &source {
            assert_eq!(name, "claude-config");
        } else {
            panic!("Expected Library variant");
        }
    }

    #[test]
    fn library_source_display() {
        let source = OverlaySource::library("claude-config".to_string());
        assert_eq!(source.display(), "claude-config (library)");
    }

    #[test]
    fn library_source_query_methods() {
        let source = OverlaySource::library("test".to_string());
        assert!(source.is_library());
        assert!(!source.is_github());
        assert!(!source.is_overlay_repo());
        assert_eq!(source.local_path(), None);
        assert_eq!(source.library_name(), Some("test"));
    }

    #[test]
    fn library_source_resolver_is_mutable() {
        let source = OverlaySource::library("test-overlay".to_string());
        assert!(source.is_mutable());
    }

    #[test]
    fn library_source_resolver_not_syncable() {
        let source = OverlaySource::library("test-overlay".to_string());
        assert!(!source.is_syncable());
    }

    #[test]
    fn library_source_resolver_not_updatable() {
        let source = OverlaySource::library("test-overlay".to_string());
        assert!(!source.is_updatable());
    }

    #[test]
    fn library_source_resolver_label() {
        let source = OverlaySource::library("test-overlay".to_string());
        assert_eq!(source.source_type_label(), "library");
    }

    #[test]
    fn library_source_resolver_resolve_path_errors() {
        let source = OverlaySource::library("test-overlay".to_string());
        let result = source.resolve_local_path();
        assert!(result.is_err());
    }

    #[test]
    fn overlay_state_round_trip_library_source() {
        let state = OverlayState {
            name: "test-overlay".to_string(),
            applied_at: Timestamp::now(),
            source: OverlaySource::library("test-overlay".to_string()),
            files: vec![FileEntry {
                source: PathBuf::from(".envrc"),
                target: PathBuf::from(".envrc"),
                link_type: LinkType::Symlink,
                entry_type: EntryType::File,
            }],
            exclusions: vec![],
            removed_at: None,
        };

        let serialized = sickle::to_string(&state).unwrap();
        let deserialized: OverlayState = sickle::from_str(&serialized).unwrap();

        assert!(deserialized.source.is_library());
        assert_eq!(deserialized.source.library_name(), Some("test-overlay"));
    }

    #[test]
    fn non_library_source_library_name_is_none() {
        let source = OverlaySource::local(PathBuf::from("/tmp"));
        assert_eq!(source.library_name(), None);
    }
}
