use anyhow::{Context, Result, bail};
use colored::Colorize;
use log::{debug, trace};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::OverlayName;
use crate::canonicalize_path;
use crate::json_merge_state::{MergeState, remove_empty_containers, set_pointer};
use crate::path_safety::{check_no_symlink_ancestors, validate_repo_relative_path};
use crate::state::{
    EntryType, LinkType, META_FILE, OVERLAYS_DIR, OverlayState, STATE_DIR, list_applied_overlays,
    load_external_states, load_overlay_state, normalize_overlay_name, remove_external_state,
    save_external_state, save_overlay_state,
};
use crate::update_git_exclude;

/// Remove all applied profiles and overlays, restoring profile-owned content first.
pub(crate) fn remove_all(target: &Path, dry_run: bool) -> Result<()> {
    let target = canonicalize_path(target, "Target directory")?;
    let profiles = crate::profile_plan::list_profile_states(&target)?;
    if profiles.is_empty() {
        return remove_overlay(&target, None, true, dry_run);
    }
    let overlays = list_applied_overlays(&target)?
        .into_iter()
        .filter(|overlay| {
            !profiles
                .iter()
                .any(|profile| profile.overlays.contains(&overlay.to_string()))
        })
        .map(|overlay| overlay.to_string())
        .collect::<Vec<_>>();
    remove_selected(&target, &overlays, profiles, dry_run)?;
    if !dry_run {
        println!("\n{} Removed all overlays and profiles", "✓".green().bold());
    }
    Ok(())
}

pub(crate) fn remove_selected(
    target: &Path,
    overlays: &[String],
    mut profiles: Vec<crate::profile::ProfileState>,
    dry_run: bool,
) -> Result<()> {
    if dry_run {
        println!(
            "{} Dry run - would remove overlays and profiles:",
            "Note:".yellow()
        );
        for profile in profiles {
            println!("  - Profile: {} ({})", profile.name, profile.harness);
            for overlay in profile.overlays {
                println!(
                    "  - Overlay: {overlay} (owned by profile '{}')",
                    profile.name
                );
            }
        }
        for overlay in overlays {
            println!("  - Overlay: {overlay}");
        }
        return Ok(());
    }

    // Check every lock before removing overlays another active profile may use.
    for profile in &profiles {
        crate::profile_plan::check_profile_removal_lock(&profile.name, profile.harness, target)?;
    }
    check_overlay_removal(
        target,
        &overlays.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    // Unwind shared-file backups in reverse application order.
    profiles.sort_by_key(|profile| std::cmp::Reverse(profile.applied_at));
    for profile in profiles {
        crate::profile_plan::remove_profile(&profile.name, profile.harness, target).with_context(
            || {
                format!(
                    "Failed to remove profile '{}' ({})",
                    profile.name, profile.harness
                )
            },
        )?;
    }
    for overlay in overlays {
        remove_overlay(target, Some(overlay.clone()), false, false)?;
    }
    Ok(())
}

pub(crate) fn check_overlay_removal(target: &Path, names: &[&str]) -> Result<()> {
    check_overlay_owners(target, names, None)
}

pub(crate) fn check_overlay_reapply(target: &Path, names: &[&str]) -> Result<()> {
    for profile in crate::profile_plan::list_profile_states(target)? {
        if profile
            .overlays
            .iter()
            .any(|overlay| names.contains(&overlay.as_str()))
        {
            crate::profile_plan::check_profile_removal_lock(
                &profile.name,
                profile.harness,
                target,
            )?;
        }
    }
    Ok(())
}

pub(crate) fn remove_overlay_for_reapply(target: &Path, name: &str) -> Result<()> {
    check_overlay_reapply(target, &[name])?;
    remove_single_overlay_files(target, &target.join(STATE_DIR).join(OVERLAYS_DIR), name)
}

fn check_overlay_owners(
    target: &Path,
    names: &[&str],
    owner: Option<(&str, crate::profile_applicators::AgentHarness)>,
) -> Result<()> {
    for profile in crate::profile_plan::list_profile_states(target)? {
        if owner == Some((profile.name.as_str(), profile.harness)) {
            continue;
        }
        if let Some(overlay) = profile
            .overlays
            .iter()
            .find(|overlay| names.contains(&overlay.as_str()))
        {
            crate::profile_plan::check_profile_removal_lock(
                &profile.name,
                profile.harness,
                target,
            )?;
            bail!(
                "Overlay '{overlay}' is managed by profile '{}' ({}); remove it with \
                 `repoverlay profile remove {} --harness {}` or select the profile in \
                 `repoverlay remove --interactive`",
                profile.name,
                profile.harness,
                profile.name,
                profile.harness
            );
        }
    }
    Ok(())
}

pub(crate) fn remove_profile_overlay(
    target: &Path,
    overlay: &str,
    profile: &str,
    harness: crate::profile_applicators::AgentHarness,
) -> Result<()> {
    let overlay = normalize_overlay_name(overlay)?;
    check_overlay_owners(target, &[&overlay], Some((profile, harness)))?;
    let overlays_dir = target.join(STATE_DIR).join(OVERLAYS_DIR);
    remove_single_overlay_files(target, &overlays_dir, &overlay)?;
    if list_applied_overlays(target)?.is_empty() {
        cleanup_state_dir(target)?;
    }
    Ok(())
}

/// Remove applied overlay(s) from a target repository.
///
/// # Workflow
///
/// 1. Load overlay state from `.repoverlay/overlays/<name>.ccl`
/// 2. Remove each file/symlink managed by the overlay
/// 3. Clean up empty parent directories
/// 4. Remove overlay section from `.git/info/exclude`
/// 5. Delete state file
/// 6. Remove external backup
/// 7. If no overlays remain, remove `.repoverlay/` directory
pub(crate) fn remove_overlay(
    target: &Path,
    name: Option<String>,
    remove_all: bool,
    dry_run: bool,
) -> Result<()> {
    debug!(
        "remove_overlay: target={}, name={:?}, remove_all={}, dry_run={}",
        target.display(),
        name,
        remove_all,
        dry_run
    );

    if dry_run {
        let target = canonicalize_path(target, "Target directory")?;
        let applied_overlays = list_applied_overlays(&target)?;
        let names = if remove_all {
            applied_overlays
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        } else {
            name.as_deref()
                .map(normalize_overlay_name)
                .transpose()?
                .into_iter()
                .collect()
        };
        check_overlay_removal(
            &target,
            &names.iter().map(String::as_str).collect::<Vec<_>>(),
        )?;

        if remove_all {
            println!("{} Dry run - would remove all overlays:", "Note:".yellow());
            for overlay_name in &applied_overlays {
                println!("  - {overlay_name}");
            }
        } else if let Some(ref name) = name {
            println!(
                "{} Dry run - would remove overlay '{}'",
                "Note:".yellow(),
                name
            );
        }
        return Ok(());
    }
    let target = canonicalize_path(target, "Target directory")?;
    let overlays_dir = target.join(STATE_DIR).join(OVERLAYS_DIR);

    if !overlays_dir.exists() {
        bail!("No overlays are currently applied in: {}", target.display());
    }

    let applied_overlays = list_applied_overlays(&target)?;
    if applied_overlays.is_empty() {
        bail!("No overlays are currently applied in: {}", target.display());
    }

    if remove_all {
        check_overlay_removal(
            &target,
            &applied_overlays
                .iter()
                .map(OverlayName::as_str)
                .collect::<Vec<_>>(),
        )?;
        // Remove all overlays
        let mut errors = Vec::new();
        for overlay_name in &applied_overlays {
            if let Err(e) = remove_single_overlay(&target, &overlays_dir, overlay_name.as_str()) {
                errors.push(format!("{overlay_name}: {e:#}"));
            }
        }

        if list_applied_overlays(&target)?.is_empty() {
            // Clean up state files but preserve library and config
            cleanup_state_dir(&target)?;
        }

        if !errors.is_empty() {
            bail!(
                "Failed to remove one or more overlays:\n{}",
                errors.join("\n")
            );
        }

        println!("\n{} Removed all overlays", "✓".green().bold());
    } else if let Some(name) = name {
        let normalized_name = normalize_overlay_name(&name)?;
        remove_single_overlay(&target, &overlays_dir, &normalized_name)?;

        // Check if any overlays remain
        let remaining = list_applied_overlays(&target)?;
        if remaining.is_empty() {
            // No overlays left, clean up state files but preserve library
            cleanup_state_dir(&target)?;
        }
    } else {
        // This path should not be reached from non-interactive contexts
        bail!("No overlay name specified. Use --all to remove all overlays, or specify a name.");
    }

    Ok(())
}

/// Remove overlay state files while preserving the library and config.
///
/// Removes `overlays/` dir and `meta.ccl` but leaves `library/`, `config.ccl`,
/// and any other non-state contents of `.repoverlay/` intact. If the state
/// directory is empty after cleanup, removes it too.
pub(crate) fn cleanup_state_dir(target: &Path) -> Result<()> {
    let state_dir = target.join(STATE_DIR);

    // Remove overlays/ subdirectory
    let overlays_dir = state_dir.join(OVERLAYS_DIR);
    if overlays_dir.exists() {
        fs::remove_dir_all(&overlays_dir)?;
    }

    // Remove meta.ccl
    let meta_file = state_dir.join(META_FILE);
    if meta_file.exists() {
        fs::remove_file(&meta_file)?;
    }

    // Remove state dir if now empty (fails silently if library/config remain)
    let _ = fs::remove_dir(&state_dir);

    Ok(())
}

/// Remove a single overlay by name.
pub(crate) fn remove_single_overlay(target: &Path, overlays_dir: &Path, name: &str) -> Result<()> {
    check_overlay_removal(target, &[name])?;
    remove_single_overlay_files(target, overlays_dir, name)
}

fn remove_single_overlay_files(target: &Path, overlays_dir: &Path, name: &str) -> Result<()> {
    debug!("remove_single_overlay: {name}");
    let state_file = overlays_dir.join(format!("{name}.ccl"));

    if !state_file.exists() {
        // List available overlays for helpful error message
        let available = list_applied_overlays(target)?;

        if available.is_empty() {
            bail!("No overlays are currently applied");
        }
        let names: Vec<&str> = available.iter().map(OverlayName::as_str).collect();
        bail!(
            "Overlay '{}' not found. Available overlays: {}",
            name,
            names.join(", ")
        );
    }

    let state = load_overlay_state(target, name)?;

    println!("{} overlay: {}", "Removing".red().bold(), state.name);

    for entry in state.file_entries() {
        validate_removal_target(target, &entry.target)?;
    }

    // Remove files and directories
    for entry in state.file_entries() {
        let file_path = target.join(&entry.target);
        trace!("removing: {}", file_path.display());

        if file_path.exists() || file_path.is_symlink() {
            if entry.link_type == LinkType::Merged {
                let _ = undo_merged_file(target, &state, &entry.target)?;
                continue;
            }
            if entry.link_type != LinkType::Merged
                && other_overlay_merges_target(target, &state.name, &entry.target)?
            {
                eprintln!(
                    "Warning: preserving {} because another overlay has a merged file there",
                    entry.target.display()
                );
                continue;
            }
            match entry.entry_type {
                EntryType::Directory => {
                    // For directory entries, check if it's a symlink or a real directory
                    if file_path.is_symlink() {
                        // Remove symlink (use remove_file on Unix, remove_dir on Windows for dir symlinks)
                        #[cfg(unix)]
                        fs::remove_file(&file_path).with_context(|| {
                            format!(
                                "Failed to remove directory symlink: {}",
                                file_path.display()
                            )
                        })?;
                        #[cfg(windows)]
                        fs::remove_dir(&file_path).with_context(|| {
                            format!(
                                "Failed to remove directory symlink: {}",
                                file_path.display()
                            )
                        })?;
                    } else {
                        // It's a copied directory, remove recursively
                        fs::remove_dir_all(&file_path).with_context(|| {
                            format!("Failed to remove directory: {}", file_path.display())
                        })?;
                    }

                    println!("  {} {}/", "-".red(), entry.target.display());
                }
                EntryType::File => {
                    fs::remove_file(&file_path)
                        .with_context(|| format!("Failed to remove: {}", file_path.display()))?;
                    println!("  {} {}", "-".red(), entry.target.display());
                }
            }

            // Remove empty parent directories (but not the target itself)
            let mut parent = file_path.parent();
            while let Some(dir) = parent {
                if dir == target {
                    break;
                }
                if dir.read_dir().is_ok_and(|mut d| d.next().is_none()) {
                    fs::remove_dir(dir).ok();
                    parent = dir.parent();
                } else {
                    break;
                }
            }
        }
    }

    // Update git exclude (remove this overlay's section)
    let exclude_entries: Vec<String> = state
        .file_entries()
        .iter()
        .map(|e| {
            let path = e.target.to_string_lossy().replace('\\', "/");
            // Add trailing slash for directories in git exclude
            match e.entry_type {
                EntryType::Directory => format!("{path}/"),
                EntryType::File => path,
            }
        })
        .collect();
    let exclude_update_result = update_git_exclude(target, name, &exclude_entries, false);

    // Remove state file
    fs::remove_file(&state_file)?;

    // Remove external backup
    if let Err(e) = remove_external_state(target, name) {
        eprintln!(
            "  {} Could not remove external backup: {}",
            "Warning:".yellow(),
            e
        );
    }

    if let Err(e) = exclude_update_result {
        return Err(e).context("Managed files were removed, but failed to update git exclude");
    }

    println!(
        "\n{} Removed {} file(s) from '{}'",
        "✓".green().bold(),
        state.file_count(),
        state.name
    );

    Ok(())
}

/// Undo one JSON merge, leaving values still managed by newer overlays intact.
pub(crate) fn undo_merged_file(
    target: &Path,
    state: &OverlayState,
    target_rel: &Path,
) -> Result<bool> {
    check_no_symlink_ancestors(target, target_rel).with_context(|| {
        format!(
            "Unsafe merged JSON target '{}': target paths must stay within the repository and must not contain symlinks",
            target_rel.display()
        )
    })?;
    let Some(data) = state.merge_json(target_rel) else {
        eprintln!(
            "Warning: cannot safely undo legacy merged JSON '{}' from overlay '{}'; leaving it untouched",
            target_rel.display(),
            state.name
        );
        return Ok(false);
    };
    let path = target.join(target_rel);
    if !path.exists() {
        return Ok(true);
    }

    let backup = MergeState::parse(data)?;
    let content = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read merged JSON target {}", path.display()))?;
    let mut current: serde_json::Value = serde_json::from_str(&content)
        .with_context(|| format!("Failed to parse merged JSON target {}", path.display()))?;
    let mut active = load_newer_merge_states(target, state)?;
    if active.iter().any(|candidate| {
        candidate
            .state
            .file_entries()
            .iter()
            .any(|entry| entry.link_type == LinkType::Merged && entry.target == target_rel)
            && candidate.state.merge_json(target_rel).is_none()
    }) {
        eprintln!(
            "Warning: preserving legacy merged JSON '{}' because another overlay has no ownership data",
            target_rel.display()
        );
        return Ok(false);
    }

    let mut protected = Vec::new();
    let mut seen_paths = BTreeSet::new();
    let mut seen_containers = BTreeSet::new();
    for candidate in &mut active {
        let Some(candidate_data) = candidate.state.merge_json(target_rel) else {
            continue;
        };
        let mut candidate_backup = MergeState::parse(candidate_data)?;
        let candidate_paths: Vec<_> = candidate_backup
            .path_entries()
            .map(|(path, prior, applied)| {
                (
                    path.to_string(),
                    prior.map(str::to_string),
                    applied.to_string(),
                )
            })
            .collect();
        for (container, prior, applied) in backup.containers() {
            if !seen_containers.contains(container)
                && (candidate_backup.has_container(container)
                    || candidate_backup.has_path(container))
            {
                seen_containers.insert(container.to_string());
                candidate_backup.rebase_before_if(container, applied, prior);
            }
        }
        for (owned_path, prior, applied) in backup.path_entries() {
            for (other_path, _, _) in &candidate_paths {
                if seen_paths.contains(owned_path) {
                    continue;
                }
                if owned_path == other_path {
                    seen_paths.insert(owned_path.to_string());
                    candidate_backup.rebase_before_if(other_path, applied, prior);
                } else if other_path.starts_with(&format!("{owned_path}/")) {
                    seen_paths.insert(owned_path.to_string());
                    candidate_backup.rebase_before_if(owned_path, applied, prior);
                } else if owned_path.starts_with(&format!("{other_path}/")) {
                    seen_paths.insert(owned_path.to_string());
                    candidate_backup
                        .rebase_descendant_before(other_path, owned_path, applied, prior)?;
                } else {
                    continue;
                }
                protected.push(other_path.clone());
            }
        }
        candidate
            .state
            .set_merge_json(target_rel.to_path_buf(), candidate_backup.serialize()?);
    }

    let protected_values: Vec<_> = protected
        .iter()
        .filter_map(|pointer| {
            let value = current.pointer(pointer)?;
            Some((pointer.clone(), serde_json::to_string(value).ok()?))
        })
        .collect();
    let mut restored_paths = Vec::new();
    for (pointer, prior, applied) in backup.path_entries() {
        if protected
            .iter()
            .any(|other| pointer == other || pointer.starts_with(&format!("{other}/")))
        {
            continue;
        }
        let has_protected_descendant = protected
            .iter()
            .any(|other| other.starts_with(&format!("{pointer}/")));
        let unchanged = current.pointer(pointer).is_some_and(|value| {
            serde_json::from_str::<serde_json::Value>(applied)
                .is_ok_and(|applied| *value == applied)
        });
        let current_parent = current.pointer(pointer).cloned();
        if unchanged {
            set_pointer(&mut current, pointer, prior)?;
            restored_paths.push(pointer.to_string());
        } else if has_protected_descendant
            && current_parent
                .as_ref()
                .is_some_and(serde_json::Value::is_object)
        {
            if let (Some(prior), Some(current_value)) = (
                prior.and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok()),
                current_parent,
            ) && prior.is_object()
            {
                let combined = crate::json_merge::deep_merge(&prior, &current_value).merged;
                set_pointer(
                    &mut current,
                    pointer,
                    Some(&serde_json::to_string(&combined)?),
                )?;
            }
            restored_paths.push(pointer.to_string());
        } else {
            eprintln!(
                "Warning: preserving edited merged JSON key '{}' in '{}'",
                pointer,
                target_rel.display()
            );
        }
    }
    for (pointer, value) in protected_values {
        set_pointer(&mut current, &pointer, Some(&value))?;
    }
    remove_empty_containers(&mut current, &backup, &restored_paths)?;
    crate::state::atomic_write(&path, &serde_json::to_string_pretty(&current)?)?;

    for candidate in active {
        if candidate.local {
            save_overlay_state(target, &candidate.state)?;
        }
        if candidate.external {
            let name = normalize_overlay_name(&candidate.state.name)?;
            save_external_state(target, &name, &candidate.state)?;
        }
    }
    Ok(true)
}

struct ActiveMergeState {
    state: OverlayState,
    local: bool,
    external: bool,
}

fn load_newer_merge_states(target: &Path, removed: &OverlayState) -> Result<Vec<ActiveMergeState>> {
    let mut active: Vec<ActiveMergeState> = load_external_states(target)?
        .into_iter()
        .filter(|state| state.name != removed.name && state.applied_at > removed.applied_at)
        .map(|state| ActiveMergeState {
            state,
            local: false,
            external: true,
        })
        .collect();
    for name in list_applied_overlays(target)? {
        if name.as_str() == removed.name {
            continue;
        }
        let local = load_overlay_state(target, name.as_str())?;
        if local.applied_at <= removed.applied_at {
            continue;
        }
        if let Some(existing) = active
            .iter_mut()
            .find(|state| state.state.name == local.name)
        {
            existing.state = local;
            existing.local = true;
        } else {
            active.push(ActiveMergeState {
                state: local,
                local: true,
                external: false,
            });
        }
    }
    active.sort_by_key(|candidate| candidate.state.applied_at);
    Ok(active)
}

pub(crate) fn other_overlay_merges_target(
    target: &Path,
    excluding: &str,
    target_rel: &Path,
) -> Result<bool> {
    for name in list_applied_overlays(target)? {
        if name.as_str() == excluding {
            continue;
        }
        if load_overlay_state(target, name.as_str())?
            .file_entries()
            .iter()
            .any(|entry| entry.link_type == LinkType::Merged && entry.target == target_rel)
        {
            return Ok(true);
        }
    }
    Ok(load_external_states(target)?.iter().any(|state| {
        state.name != excluding
            && state
                .file_entries()
                .iter()
                .any(|entry| entry.link_type == LinkType::Merged && entry.target == target_rel)
    }))
}

/// Check that a managed path from overlay state is safe to delete: it must stay
/// within the repository and have no symlinked ancestors.
pub(crate) fn validate_removal_target(repo_root: &Path, target_rel: &Path) -> Result<()> {
    validate_repo_relative_path(target_rel).with_context(|| {
        format!(
            "Unsafe state target '{}': managed paths must stay within the repository",
            target_rel.display()
        )
    })?;

    if let Some(parent) = target_rel.parent()
        && !parent.as_os_str().is_empty()
    {
        check_no_symlink_ancestors(repo_root, parent).with_context(|| {
            format!(
                "Unsafe state target '{}': managed path ancestors must not contain symlinks",
                target_rel.display()
            )
        })?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;
    use tempfile::TempDir;

    fn create_test_repo() -> TempDir {
        let dir = TempDir::new().unwrap();
        Command::new("git")
            .args(["init"])
            .current_dir(dir.path())
            .output()
            .expect("Failed to init git repo");
        dir
    }

    #[test]
    fn selected_removal_preserves_unselected_profiles_and_repository_configuration() {
        let repo = create_test_repo();
        let target = repo.path().canonicalize().unwrap();
        let profile = crate::profile::ProfileConfig {
            instructions: vec![crate::profile::InstructionConfig {
                content: Some("Keep this profile.".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        crate::profile_plan::apply_profile_config(
            "retained",
            crate::profile_applicators::AgentHarness::Claude,
            &target,
            &profile,
        )
        .unwrap();
        fs::write(target.join(".repoverlay/config.ccl"), "profiles =\n").unwrap();
        fs::create_dir_all(target.join(".repoverlay/library")).unwrap();
        fs::write(target.join(".repoverlay/library/keep"), "library").unwrap();
        let overlay = TempDir::new().unwrap();
        fs::write(overlay.path().join(".standalone"), "overlay").unwrap();
        crate::apply_overlay(
            overlay.path().to_str().unwrap(),
            &target,
            &crate::ApplyOptions {
                name_override: Some("standalone".into()),
                ..Default::default()
            },
        )
        .unwrap();
        remove_selected(&target, &["standalone".into()], Vec::new(), false).unwrap();
        assert!(!target.join(".standalone").exists());
        assert!(
            target
                .join(".repoverlay/profiles/retained.claude.ccl")
                .exists()
        );
        assert!(target.join("CLAUDE.md").exists());
        assert_eq!(
            fs::read_to_string(target.join(".repoverlay/config.ccl")).unwrap(),
            "profiles =\n"
        );
        assert_eq!(
            fs::read_to_string(target.join(".repoverlay/library/keep")).unwrap(),
            "library"
        );

        let profiles = crate::profile_plan::list_profile_states(&target).unwrap();
        remove_selected(&target, &[], profiles.clone(), true).unwrap();
        assert!(target.join("CLAUDE.md").exists());
        remove_selected(&target, &[], profiles, false).unwrap();
        assert!(!target.join("CLAUDE.md").exists());
        assert!(target.join(".repoverlay/config.ccl").exists());
        assert!(target.join(".repoverlay/library/keep").exists());
    }

    // Tests for remove_single_overlay
    mod remove_single_overlay_tests {
        use super::*;
        use crate::state::{FileEntry, LinkType, OverlayState};
        use crate::{ApplyOptions, apply_overlay};

        fn create_test_repo_with_overlay() -> (TempDir, String) {
            let repo = create_test_repo();
            let overlay = TempDir::new().unwrap();
            fs::write(overlay.path().join(".envrc"), "export FOO=bar").unwrap();

            apply_overlay(
                overlay.path().to_str().unwrap(),
                repo.path(),
                &ApplyOptions {
                    force_copy: true,
                    name_override: Some("test-overlay".to_string()),
                    ..ApplyOptions::default()
                },
            )
            .unwrap();

            let overlays_dir = repo
                .path()
                .join(STATE_DIR)
                .join(OVERLAYS_DIR)
                .to_string_lossy()
                .to_string();
            (repo, overlays_dir)
        }

        #[test]
        fn removes_applied_overlay_files() {
            let (repo, _) = create_test_repo_with_overlay();
            let overlays_dir = repo.path().join(STATE_DIR).join(OVERLAYS_DIR);

            assert!(repo.path().join(".envrc").exists());

            remove_single_overlay(repo.path(), &overlays_dir, "test-overlay").unwrap();

            assert!(!repo.path().join(".envrc").exists());
        }

        #[test]
        fn removes_state_file() {
            let (repo, _) = create_test_repo_with_overlay();
            let overlays_dir = repo.path().join(STATE_DIR).join(OVERLAYS_DIR);

            let state_file = overlays_dir.join("test-overlay.ccl");
            assert!(state_file.exists());

            remove_single_overlay(repo.path(), &overlays_dir, "test-overlay").unwrap();

            assert!(!state_file.exists());
        }

        #[test]
        fn removes_git_exclude_section() {
            let (repo, _) = create_test_repo_with_overlay();
            let overlays_dir = repo.path().join(STATE_DIR).join(OVERLAYS_DIR);

            let exclude_path = repo.path().join(".git/info/exclude");
            let content_before = fs::read_to_string(&exclude_path).unwrap();
            assert!(content_before.contains("# repoverlay:test-overlay start"));

            remove_single_overlay(repo.path(), &overlays_dir, "test-overlay").unwrap();

            let content_after = fs::read_to_string(&exclude_path).unwrap();
            assert!(!content_after.contains("# repoverlay:test-overlay"));
        }

        #[test]
        fn nonexistent_overlay_returns_error() {
            let (repo, _) = create_test_repo_with_overlay();
            let overlays_dir = repo.path().join(STATE_DIR).join(OVERLAYS_DIR);

            // Try to remove non-existent overlay when there's a real one applied
            let result = remove_single_overlay(repo.path(), &overlays_dir, "nonexistent");
            assert!(result.is_err());
            let err = result.unwrap_err().to_string();
            assert!(
                err.contains("not found"),
                "Error should contain 'not found': {err}"
            );
            assert!(
                err.contains("test-overlay"),
                "Error should list available overlays: {err}"
            );
        }

        #[test]
        fn nonexistent_overlay_with_no_overlays_applied() {
            let repo = create_test_repo();
            let overlays_dir = repo.path().join(STATE_DIR).join(OVERLAYS_DIR);
            fs::create_dir_all(&overlays_dir).unwrap();

            let result = remove_single_overlay(repo.path(), &overlays_dir, "nonexistent");
            assert!(result.is_err());
            let err = result.unwrap_err().to_string();
            assert!(err.contains("No overlays are currently applied"));
        }

        #[test]
        fn removes_nested_file_and_cleans_parent_dir() {
            let repo = create_test_repo();
            let overlay = TempDir::new().unwrap();
            fs::create_dir_all(overlay.path().join(".vscode")).unwrap();
            fs::write(
                overlay.path().join(".vscode/settings.json"),
                r#"{"editor.tabSize": 2}"#,
            )
            .unwrap();

            apply_overlay(
                overlay.path().to_str().unwrap(),
                repo.path(),
                &ApplyOptions {
                    force_copy: true,
                    name_override: Some("nested-overlay".to_string()),
                    ..ApplyOptions::default()
                },
            )
            .unwrap();

            assert!(repo.path().join(".vscode/settings.json").exists());
            assert!(repo.path().join(".vscode").exists());

            let overlays_dir = repo.path().join(STATE_DIR).join(OVERLAYS_DIR);
            remove_single_overlay(repo.path(), &overlays_dir, "nested-overlay").unwrap();

            assert!(!repo.path().join(".vscode/settings.json").exists());
            // Parent .vscode should be cleaned up since it's empty
            assert!(!repo.path().join(".vscode").exists());
        }

        #[cfg(unix)]
        #[test]
        fn rejects_tampered_state_target_through_symlink_ancestor() {
            use std::os::unix::fs::symlink;

            let (repo, _) = create_test_repo_with_overlay();
            let overlays_dir = repo.path().join(STATE_DIR).join(OVERLAYS_DIR);
            let state_file = overlays_dir.join("test-overlay.ccl");
            let outside = TempDir::new().unwrap();
            let external_file = outside.path().join("victim.txt");
            fs::write(&external_file, "keep me").unwrap();
            symlink(outside.path(), repo.path().join("linked")).unwrap();

            let content = fs::read_to_string(&state_file).unwrap();
            let mut state: OverlayState = sickle::from_str(&content).unwrap();
            state.files = vec![FileEntry {
                source: Path::new("victim.txt").to_path_buf(),
                target: Path::new("linked/victim.txt").to_path_buf(),
                link_type: LinkType::Copy,
                entry_type: EntryType::File,
            }];
            fs::write(&state_file, sickle::to_string(&state).unwrap()).unwrap();

            let result = remove_single_overlay(repo.path(), &overlays_dir, "test-overlay");

            assert!(result.is_err());
            assert_eq!(fs::read_to_string(external_file).unwrap(), "keep me");
            assert!(
                state_file.exists(),
                "state should remain for failed removal"
            );
        }
    }

    // Tests for cleanup_state_dir
    mod cleanup_state_dir_tests {
        use super::*;
        use crate::testutil::create_test_repo;

        #[test]
        fn preserves_library_directory() {
            let repo = create_test_repo();
            let state_dir = repo.path().join(STATE_DIR);
            let library_dir = state_dir.join("library").join("my-overlay");
            let overlays_dir = state_dir.join(OVERLAYS_DIR);

            // Set up: state files + library
            fs::create_dir_all(&library_dir).unwrap();
            fs::write(library_dir.join("file.txt"), "content").unwrap();
            fs::create_dir_all(&overlays_dir).unwrap();
            fs::write(overlays_dir.join("test.ccl"), "state").unwrap();
            fs::write(state_dir.join(META_FILE), "version = 1").unwrap();

            cleanup_state_dir(repo.path()).unwrap();

            // Library should survive
            assert!(library_dir.join("file.txt").exists());
            // State files should be gone
            assert!(!overlays_dir.exists());
            assert!(!state_dir.join(META_FILE).exists());
            // State dir itself should still exist (library is inside)
            assert!(state_dir.exists());
        }

        #[test]
        fn removes_empty_state_dir() {
            let repo = create_test_repo();
            let state_dir = repo.path().join(STATE_DIR);
            let overlays_dir = state_dir.join(OVERLAYS_DIR);

            // Set up: only state files, no library
            fs::create_dir_all(&overlays_dir).unwrap();
            fs::write(overlays_dir.join("test.ccl"), "state").unwrap();
            fs::write(state_dir.join(META_FILE), "version = 1").unwrap();

            cleanup_state_dir(repo.path()).unwrap();

            // Everything should be gone
            assert!(!state_dir.exists());
        }

        #[test]
        fn idempotent_when_already_clean() {
            let repo = create_test_repo();

            // No state dir at all — should not error
            cleanup_state_dir(repo.path()).unwrap();
            cleanup_state_dir(repo.path()).unwrap();
        }

        #[test]
        fn preserves_config_file() {
            let repo = create_test_repo();
            let state_dir = repo.path().join(STATE_DIR);
            let overlays_dir = state_dir.join(OVERLAYS_DIR);

            fs::create_dir_all(&overlays_dir).unwrap();
            fs::write(overlays_dir.join("test.ccl"), "state").unwrap();
            fs::write(state_dir.join("config.ccl"), "library_path = custom").unwrap();

            cleanup_state_dir(repo.path()).unwrap();

            // Config should survive
            assert!(state_dir.join("config.ccl").exists());
            assert!(!overlays_dir.exists());
        }
    }

    // Tests for remove_overlay
    mod remove_overlay_tests {
        use super::*;
        use crate::{ApplyOptions, apply_overlay};

        #[test]
        fn remove_all_removes_all_overlays() {
            let repo = create_test_repo();
            let overlay1 = TempDir::new().unwrap();
            fs::write(overlay1.path().join("file1.txt"), "content1").unwrap();
            let overlay2 = TempDir::new().unwrap();
            fs::write(overlay2.path().join("file2.txt"), "content2").unwrap();

            // Apply two overlays
            apply_overlay(
                overlay1.path().to_str().unwrap(),
                repo.path(),
                &ApplyOptions {
                    force_copy: true,
                    name_override: Some("overlay-1".to_string()),
                    ..ApplyOptions::default()
                },
            )
            .unwrap();

            apply_overlay(
                overlay2.path().to_str().unwrap(),
                repo.path(),
                &ApplyOptions {
                    force_copy: true,
                    name_override: Some("overlay-2".to_string()),
                    ..ApplyOptions::default()
                },
            )
            .unwrap();

            let canonical = repo.path().canonicalize().unwrap();
            assert!(canonical.join("file1.txt").exists());
            assert!(canonical.join("file2.txt").exists());

            // Remove all
            remove_overlay(&canonical, None, true, false).unwrap();

            assert!(!canonical.join("file1.txt").exists());
            assert!(!canonical.join("file2.txt").exists());
            assert!(!canonical.join(STATE_DIR).exists());
        }

        #[test]
        fn remove_by_name_removes_single_overlay() {
            let repo = create_test_repo();
            let overlay = TempDir::new().unwrap();
            fs::write(overlay.path().join("file.txt"), "content").unwrap();

            apply_overlay(
                overlay.path().to_str().unwrap(),
                repo.path(),
                &ApplyOptions {
                    force_copy: true,
                    name_override: Some("test-overlay".to_string()),
                    ..ApplyOptions::default()
                },
            )
            .unwrap();

            let canonical = repo.path().canonicalize().unwrap();
            remove_overlay(&canonical, Some("test-overlay".to_string()), false, false).unwrap();

            assert!(!canonical.join("file.txt").exists());
        }

        #[test]
        fn remove_no_overlays_applied_fails() {
            let repo = create_test_repo();
            let canonical = repo.path().canonicalize().unwrap();

            let result = remove_overlay(&canonical, None, true, false);
            assert!(result.is_err());
            assert!(result.unwrap_err().to_string().contains("No overlays"));
        }

        #[test]
        fn remove_no_name_no_all_fails() {
            let repo = create_test_repo();
            let overlay = TempDir::new().unwrap();
            fs::write(overlay.path().join("file.txt"), "content").unwrap();

            apply_overlay(
                overlay.path().to_str().unwrap(),
                repo.path(),
                &ApplyOptions {
                    force_copy: true,
                    name_override: Some("test".to_string()),
                    ..ApplyOptions::default()
                },
            )
            .unwrap();

            let canonical = repo.path().canonicalize().unwrap();
            let result = remove_overlay(&canonical, None, false, false);
            assert!(result.is_err());
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("No overlay name specified")
            );
        }

        #[test]
        fn dry_run_does_not_remove() {
            let repo = create_test_repo();
            let overlay = TempDir::new().unwrap();
            fs::write(overlay.path().join("file.txt"), "content").unwrap();

            apply_overlay(
                overlay.path().to_str().unwrap(),
                repo.path(),
                &ApplyOptions {
                    force_copy: true,
                    name_override: Some("test".to_string()),
                    ..ApplyOptions::default()
                },
            )
            .unwrap();

            let canonical = repo.path().canonicalize().unwrap();
            // Dry run with --all
            remove_overlay(&canonical, None, true, true).unwrap();
            // Files should still exist
            assert!(canonical.join("file.txt").exists());

            // Dry run with specific name
            remove_overlay(&canonical, Some("test".to_string()), false, true).unwrap();
            assert!(canonical.join("file.txt").exists());
        }

        #[test]
        fn remove_last_overlay_cleans_state_dir() {
            let repo = create_test_repo();
            let overlay = TempDir::new().unwrap();
            fs::write(overlay.path().join("file.txt"), "content").unwrap();

            apply_overlay(
                overlay.path().to_str().unwrap(),
                repo.path(),
                &ApplyOptions {
                    force_copy: true,
                    name_override: Some("only-overlay".to_string()),
                    ..ApplyOptions::default()
                },
            )
            .unwrap();

            let canonical = repo.path().canonicalize().unwrap();
            assert!(canonical.join(STATE_DIR).exists());

            remove_overlay(&canonical, Some("only-overlay".to_string()), false, false).unwrap();

            // State dir should be cleaned up when last overlay is removed
            assert!(!canonical.join(STATE_DIR).exists());
        }

        #[test]
        fn remove_reports_error_when_git_exclude_cleanup_fails_after_removing_files() {
            let repo = create_test_repo();
            let overlay = TempDir::new().unwrap();
            fs::write(overlay.path().join("file.txt"), "content").unwrap();

            apply_overlay(
                overlay.path().to_str().unwrap(),
                repo.path(),
                &ApplyOptions {
                    force_copy: true,
                    name_override: Some("exclude-cleanup-fails".to_string()),
                    ..ApplyOptions::default()
                },
            )
            .unwrap();

            let canonical = repo.path().canonicalize().unwrap();
            let exclude_path = canonical.join(".git/info/exclude");
            fs::remove_file(&exclude_path).unwrap();
            fs::create_dir(&exclude_path).unwrap();

            let result = remove_overlay(
                &canonical,
                Some("exclude-cleanup-fails".to_string()),
                false,
                false,
            );

            assert!(result.is_err());
            let error = result.unwrap_err().to_string();
            assert!(error.contains("Managed files were removed"));
            assert!(error.contains("failed to update git exclude"));
            assert!(!canonical.join("file.txt").exists());
            assert!(
                !canonical
                    .join(STATE_DIR)
                    .join(OVERLAYS_DIR)
                    .join("exclude-cleanup-fails.ccl")
                    .exists()
            );
        }

        #[test]
        fn remove_all_continues_after_git_exclude_cleanup_failure() {
            let repo = create_test_repo();
            let overlay_one = TempDir::new().unwrap();
            fs::write(overlay_one.path().join("one.txt"), "one").unwrap();
            let overlay_two = TempDir::new().unwrap();
            fs::write(overlay_two.path().join("two.txt"), "two").unwrap();

            apply_overlay(
                overlay_one.path().to_str().unwrap(),
                repo.path(),
                &ApplyOptions {
                    force_copy: true,
                    name_override: Some("one".to_string()),
                    ..ApplyOptions::default()
                },
            )
            .unwrap();
            apply_overlay(
                overlay_two.path().to_str().unwrap(),
                repo.path(),
                &ApplyOptions {
                    force_copy: true,
                    name_override: Some("two".to_string()),
                    ..ApplyOptions::default()
                },
            )
            .unwrap();

            let canonical = repo.path().canonicalize().unwrap();
            let exclude_path = canonical.join(".git/info/exclude");
            fs::remove_file(&exclude_path).unwrap();
            fs::create_dir(&exclude_path).unwrap();

            let result = remove_overlay(&canonical, None, true, false);

            assert!(result.is_err());
            let error = result.unwrap_err().to_string();
            assert!(error.contains("Failed to remove one or more overlays"));
            assert!(!canonical.join("one.txt").exists());
            assert!(!canonical.join("two.txt").exists());
            assert!(!canonical.join(STATE_DIR).exists());
        }
    }
}
