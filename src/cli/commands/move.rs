use anyhow::{Context, Result, bail};
use colored::Colorize;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::config::load_config;
use crate::library;
use crate::overlay_repo::copy_dir_recursive;
use crate::path_safety::validate_path_component;
use crate::remove::validate_removal_target;
use crate::sources::SourceManager;
use crate::state::{
    EntryType, LinkType, OverlaySource, load_overlay_state, normalize_overlay_name,
    save_external_state, save_overlay_state,
};
use crate::upstream::detect_repo_identity;

use super::resolve_target;

/// Handle the `move` command.
pub(crate) fn handle_move_command(
    overlay: &str,
    to: &str,
    target: &Path,
    force: bool,
    name_override: Option<&str>,
    target_repo: Option<&str>,
    dry_run: bool,
) -> Result<()> {
    let target = resolve_target(Some(target.to_path_buf()))?;
    let normalized_name = normalize_overlay_name(overlay)?;

    // Load current overlay state
    let mut state = load_overlay_state(&target, &normalized_name)?;

    // Resolve current source path
    let current_source_path = resolve_source_path(&target, &state.source)?;
    if !current_source_path.is_dir() {
        bail!(
            "Overlay source not found: {}",
            current_source_path.display()
        );
    }

    // Determine destination name
    let dest_name = name_override.unwrap_or(overlay);
    validate_path_component(dest_name)
        .with_context(|| format!("Invalid destination name: '{dest_name}'"))?;

    // Parse and resolve destination
    let destination = parse_destination(to, &target, dest_name, target_repo)?;

    // Check for circular move (same location)
    if matches!(destination, Destination::Library { .. })
        && matches!(state.source, OverlaySource::Library { .. })
        && name_override.is_none()
    {
        eprintln!(
            "{} Overlay '{}' is already in the library — nothing to do.",
            "Warning:".yellow(),
            overlay
        );
        return Ok(());
    }

    let dest_path = destination.path();

    // `--force` deletes the destination and a finished move deletes the source,
    // so overlapping paths would destroy the overlay's only copy.
    let resolved_source = resolve_path(&current_source_path)?;
    let resolved_dest = resolve_path(dest_path)?;
    if resolved_source == resolved_dest {
        eprintln!(
            "{} Source and destination are the same — nothing to do.",
            "Warning:".yellow(),
        );
        return Ok(());
    }
    if resolved_source.starts_with(&resolved_dest) || resolved_dest.starts_with(&resolved_source) {
        bail!(
            "Cannot move overlay: source and destination must not contain each other.\n\
             Source:      {}\n\
             Destination: {}",
            resolved_source.display(),
            resolved_dest.display()
        );
    }

    // Relinking replaces files at these paths, so check them all up front.
    for entry in state.file_entries() {
        validate_removal_target(&target, &entry.target)?;
    }

    if dry_run {
        println!("{} Dry run — would move overlay:", "Note:".yellow());
        println!("  From: {}", current_source_path.display());
        println!("  To:   {}", dest_path.display());
        return Ok(());
    }

    // Check for conflicts at destination
    if dest_path.exists() {
        if !force {
            bail!(
                "Destination already exists: {}. Use --force to overwrite or --name to rename.",
                dest_path.display()
            );
        }
        if !dest_path.is_dir() {
            bail!("Destination is not a directory: {}", dest_path.display());
        }
    }

    println!(
        "{} overlay '{}' to {}",
        "Moving".green().bold(),
        overlay,
        destination.display_label()
    );

    // Step 1: Copy to destination
    copy_into_place(&current_source_path, dest_path)
        .with_context(|| format!("Failed to copy overlay to: {}", dest_path.display()))?;

    // Step 2: Update state source reference
    let new_source = destination.to_overlay_source(dest_name);
    state.source = new_source;

    save_overlay_state(&target, &state)?;
    // Best-effort external state update
    if let Err(e) = save_external_state(&target, &normalized_name, &state) {
        eprintln!(
            "  {} Could not update external backup: {}",
            "Warning:".yellow(),
            e
        );
    }

    // Step 3: Re-create symlinks pointing to new location
    let mut relinked = 0;
    for entry in state.file_entries() {
        if entry.link_type != LinkType::Symlink {
            continue;
        }

        let symlink_path = target.join(&entry.target);
        if !symlink_path.is_symlink() {
            continue;
        }

        let new_link_target = dest_path.join(&entry.source);

        // Remove old symlink
        #[cfg(unix)]
        {
            fs::remove_file(&symlink_path).with_context(|| {
                format!("Failed to remove old symlink: {}", symlink_path.display())
            })?;
        }
        #[cfg(windows)]
        {
            if entry.entry_type == EntryType::Directory {
                fs::remove_dir(&symlink_path).with_context(|| {
                    format!("Failed to remove old symlink: {}", symlink_path.display())
                })?;
            } else {
                fs::remove_file(&symlink_path).with_context(|| {
                    format!("Failed to remove old symlink: {}", symlink_path.display())
                })?;
            }
        }

        // Create new symlink
        let kind = match entry.entry_type {
            EntryType::File => crate::fs_util::SymlinkKind::File,
            EntryType::Directory => crate::fs_util::SymlinkKind::Dir,
        };
        crate::fs_util::create_symlink(&new_link_target, &symlink_path, kind)
            .with_context(|| format!("Failed to create symlink: {}", symlink_path.display()))?;

        relinked += 1;
    }

    // Step 4: Delete from source location
    if current_source_path.exists() {
        fs::remove_dir_all(&current_source_path).with_context(|| {
            format!(
                "Failed to remove old source: {}",
                current_source_path.display()
            )
        })?;
    }

    println!(
        "\n{} Moved '{}' to {}",
        "✓".green().bold(),
        overlay,
        dest_path.display()
    );

    if relinked > 0 {
        println!("  Re-linked {relinked} symlink(s)");
    }

    if matches!(destination, Destination::SourceRepo { .. }) {
        println!(
            "\n{} Changes are not committed. Commit and push in the source repo to make them available.",
            "Note:".yellow().bold()
        );
    }

    Ok(())
}

/// Copy `source` to `dest`, replacing any existing directory there only once the
/// copy is complete.
///
/// The copy is staged beside `dest` so it can be renamed into place.
fn copy_into_place(source: &Path, dest: &Path) -> Result<()> {
    let parent = match dest.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)
        .with_context(|| format!("Failed to create directory: {}", parent.display()))?;
    let staging = tempfile::Builder::new()
        .prefix(".repoverlay-move-")
        .tempdir_in(parent)
        .with_context(|| format!("Failed to create staging directory in {}", parent.display()))?;

    let staged = staging.path().join("new");
    fs::create_dir(&staged)?;
    copy_dir_recursive(source, &staged)?;

    let backup = staging.path().join("old");
    let result = swap_into_place(&staged, dest, &backup);
    if result.is_err() && backup.exists() {
        // The old destination could not be put back, so do not delete it.
        let kept = staging.keep();
        return result.with_context(|| {
            format!(
                "The previous destination was kept at {}",
                kept.join("old").display()
            )
        });
    }
    result
}

/// Rename `staged` to `dest`. An existing `dest` is moved to `backup` first and
/// put back if the rename fails.
fn swap_into_place(staged: &Path, dest: &Path, backup: &Path) -> Result<()> {
    let had_dest = dest.exists();
    if had_dest {
        fs::rename(dest, backup)
            .with_context(|| format!("Failed to move aside: {}", dest.display()))?;
    }
    if let Err(err) = fs::rename(staged, dest) {
        if had_dest {
            fs::rename(backup, dest)
                .with_context(|| format!("Failed to restore: {}", dest.display()))?;
        }
        return Err(err).with_context(|| format!("Failed to replace: {}", dest.display()));
    }
    Ok(())
}

/// Parsed destination for a move operation.
enum Destination {
    Library {
        path: PathBuf,
    },
    Path {
        path: PathBuf,
    },
    SourceRepo {
        /// Full path where the overlay will be placed: `<source-base>/org/repo/name`
        path: PathBuf,
        source_name: String,
        org: String,
        repo: String,
        overlay_name: String,
    },
}

impl Destination {
    fn path(&self) -> &Path {
        match self {
            Self::Library { path } | Self::Path { path } | Self::SourceRepo { path, .. } => path,
        }
    }

    fn display_label(&self) -> String {
        match self {
            Self::Library { path } => format!("library ({})", path.display()),
            Self::Path { path } => path.display().to_string(),
            Self::SourceRepo {
                source_name,
                org,
                repo,
                overlay_name,
                ..
            } => format!("source:{source_name} ({org}/{repo}/{overlay_name})"),
        }
    }

    fn to_overlay_source(&self, name: &str) -> OverlaySource {
        match self {
            Self::Library { .. } => OverlaySource::library(name.to_string()),
            Self::Path { path } => OverlaySource::local(path.clone()),
            Self::SourceRepo {
                source_name,
                org,
                repo,
                overlay_name,
                ..
            } => OverlaySource::OverlayRepo {
                org: org.clone(),
                repo: repo.clone(),
                name: overlay_name.clone(),
                commit: "local".to_string(),
                resolved_via: None,
                source_name: Some(source_name.clone()),
            },
        }
    }
}

/// Parse the `--to` argument into a resolved destination.
fn parse_destination(
    to: &str,
    target: &Path,
    dest_name: &str,
    target_repo: Option<&str>,
) -> Result<Destination> {
    if to == "library" {
        let library_path = library::get_library_path(target)?;
        let dest = library_path.join(dest_name);
        Ok(Destination::Library { path: dest })
    } else if let Some(source_name) = to.strip_prefix("source:") {
        resolve_source_destination(source_name, target, dest_name, target_repo)
    } else {
        let base = PathBuf::from(to);
        let dest = base.join(dest_name);
        Ok(Destination::Path { path: dest })
    }
}

/// Resolve a `source:<name>` destination to a concrete filesystem path.
fn resolve_source_destination(
    source_name: &str,
    target: &Path,
    dest_name: &str,
    target_repo: Option<&str>,
) -> Result<Destination> {
    let config = load_config(Some(target))?;
    let source_mgr = SourceManager::new(config.sources, Some(target))?;

    let source_base = source_mgr
        .get_source_base_path(source_name)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "No source named '{source_name}' is configured. \
                 Use `repoverlay source list` to see available sources."
            )
        })?
        .to_path_buf();

    let (org, repo) = resolve_org_repo(target, target_repo)?;

    let dest = source_base.join(&org).join(&repo).join(dest_name);

    Ok(Destination::SourceRepo {
        path: dest,
        source_name: source_name.to_string(),
        org,
        repo,
        overlay_name: dest_name.to_string(),
    })
}

/// Resolve the org/repo pair from `--target-repo` flag or by detecting the git origin remote.
fn resolve_org_repo(target: &Path, target_repo: Option<&str>) -> Result<(String, String)> {
    if let Some(tr) = target_repo {
        return parse_target_repo(tr);
    }

    let identity = detect_repo_identity(target)?.ok_or_else(|| {
        anyhow::anyhow!(
            "Could not detect the target repository org/repo from git remotes.\n\
             Specify it explicitly with --target-repo org/repo."
        )
    })?;

    identity.origin.or(identity.upstream).ok_or_else(|| {
        anyhow::anyhow!(
            "Could not parse a GitHub org/repo from the git remotes.\n\
             Specify it explicitly with --target-repo org/repo."
        )
    })
}

/// Parse a `org/repo` string into its two components.
fn parse_target_repo(target_repo: &str) -> Result<(String, String)> {
    let mut parts = target_repo.splitn(2, '/');
    let org = parts.next().unwrap_or("").trim();
    let repo = parts.next().unwrap_or("").trim();
    if org.is_empty() || repo.is_empty() {
        bail!(
            "--target-repo must be in 'org/repo' format (e.g. acme/my-app), got: '{target_repo}'"
        );
    }
    for part in [org, repo] {
        validate_path_component(part)
            .with_context(|| format!("Invalid --target-repo: '{target_repo}'"))?;
    }
    Ok((org.to_string(), repo.to_string()))
}

/// Resolve the filesystem path for the current overlay source.
fn resolve_source_path(target: &Path, source: &OverlaySource) -> Result<PathBuf> {
    match source {
        OverlaySource::Library { name } => {
            let library_path = library::get_library_path(target)?;
            Ok(library_path.join(name))
        }
        OverlaySource::Local { path, .. } => Ok(path.clone()),
        OverlaySource::GitHub { .. } => {
            bail!("Cannot move a GitHub-sourced overlay. Import it to the library first.")
        }
        OverlaySource::OverlayRepo { .. } => {
            bail!(
                "Cannot move an overlay-repo-sourced overlay directly. \
                 Import it to the library first."
            )
        }
    }
}

/// Resolve symlinks and `..` in a path whose trailing components may not exist.
fn resolve_path(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)
        .with_context(|| format!("Failed to resolve path: {}", path.display()))?;

    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Prefix(_) | Component::RootDir => resolved.push(component),
            Component::Normal(_) => {
                resolved.push(component);
                if let Ok(canonical) = resolved.canonicalize() {
                    resolved = canonical;
                }
            }
        }
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_target_repo_rejects_path_traversal() {
        assert!(parse_target_repo("acme/my-app").is_ok());
        for bad in ["../..", "acme/..", "acme/../other"] {
            assert!(parse_target_repo(bad).is_err(), "should reject {bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn resolve_path_follows_symlinks_before_missing_components() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join("real")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();

        assert_eq!(
            resolve_path(&root.join("link/missing/../new")).unwrap(),
            root.join("real/new")
        );
    }
}

#[cfg(test)]
mod swap_tests {
    use super::*;

    #[test]
    fn swap_restores_destination_when_replacement_fails() {
        let dir = tempfile::TempDir::new().unwrap();
        let dest = dir.path().join("dest");
        let backup = dir.path().join("backup");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("old.txt"), "keep me").unwrap();

        // A staged directory that does not exist makes the second rename fail.
        let result = swap_into_place(&dir.path().join("missing"), &dest, &backup);

        assert!(result.is_err());
        assert_eq!(fs::read_to_string(dest.join("old.txt")).unwrap(), "keep me");
        assert!(!backup.exists());
    }
}
