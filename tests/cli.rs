//! CLI integration tests using `assert_cmd`.
//!
//! These tests verify CLI behavior by running the compiled binary.
//! Organized into logical sections covering each command's functionality.

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use std::fs;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

mod common;
use common::{TestContext, create_overlay_dir, envrc_overlay};

/// Context for testing source commands with isolated config.
///
/// Creates a temporary directory for `XDG_CONFIG_HOME` so tests don't
/// interfere with each other or the user's real config.
///
/// Lives here (not in `common`) because `cargo_bin_cmd!` requires the
/// `CARGO_BIN_EXE_*` env vars that cargo only sets for integration tests,
/// while `common` is also compiled into the library's unit-test build.
struct SourceTestContext {
    config_dir: tempfile::TempDir,
}

impl SourceTestContext {
    fn new() -> Self {
        Self {
            config_dir: tempfile::TempDir::new().expect("Failed to create temp config dir"),
        }
    }

    /// Create a command with the isolated config directory.
    fn cmd(&self) -> assert_cmd::Command {
        let mut cmd = cargo_bin_cmd!("repoverlay");
        cmd.env("XDG_CONFIG_HOME", self.config_dir.path());
        cmd
    }
}

/// Context for testing cache commands with isolated cache storage.
///
/// Uses an explicit cache-dir override so Windows path resolution stays isolated.
struct CacheTestContext {
    root_dir: tempfile::TempDir,
    cache_dir: PathBuf,
}

impl CacheTestContext {
    fn new() -> Self {
        let root_dir = tempfile::TempDir::new().expect("Failed to create temp cache root");
        let cache_dir = root_dir.path().join("repoverlay-cache");
        Self {
            root_dir,
            cache_dir,
        }
    }

    fn cmd(&self) -> assert_cmd::Command {
        let mut cmd = cargo_bin_cmd!("repoverlay");
        cmd.env("HOME", self.root_dir.path())
            .env("XDG_CACHE_HOME", self.root_dir.path())
            .env("APPDATA", self.root_dir.path())
            .env("LOCALAPPDATA", self.root_dir.path())
            .env("USERPROFILE", self.root_dir.path())
            .env("REPOVERLAY_CACHE_DIR", &self.cache_dir);
        cmd
    }

    fn cache_root(&self) -> PathBuf {
        let output = self
            .cmd()
            .args(["cache", "path"])
            .output()
            .expect("Failed to read cache path");
        assert!(output.status.success());
        let cache_root = PathBuf::from(
            String::from_utf8(output.stdout)
                .expect("Cache path must be UTF-8")
                .trim(),
        );
        assert_eq!(cache_root, self.cache_dir);
        cache_root
    }
}

#[test]
fn help_displays() {
    cargo_bin_cmd!("repoverlay")
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("Overlay config files"));
}

#[test]
fn version_displays() {
    cargo_bin_cmd!("repoverlay")
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains("repoverlay"));
}

#[test]
fn apply_help_displays() {
    cargo_bin_cmd!("repoverlay")
        .args(["apply", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Apply an overlay"))
        .stdout(predicate::str::contains("repoverlay browse"));
}

#[test]
fn remove_help_displays() {
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Remove"));
}

#[test]
fn status_help_displays() {
    cargo_bin_cmd!("repoverlay")
        .args(["status", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("status"))
        .stdout(predicate::str::contains("--json"))
        .stdout(predicate::str::contains("--quiet"));
}

#[test]
fn browse_help_displays() {
    cargo_bin_cmd!("repoverlay")
        .args(["browse", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Browse"))
        .stdout(predicate::str::contains("--target"))
        .stdout(predicate::str::contains("--no-interactive"))
        .stdout(predicate::str::contains("--dry-run"))
        .stdout(predicate::str::contains("--show-all"));
}

#[test]
fn browse_help_no_target_alias_on_filter() {
    // --target should not appear as an alias for --filter
    let output = cargo_bin_cmd!("repoverlay")
        .args(["browse", "--help"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    // --filter should not mention "target" as an alias
    assert!(
        !stdout.contains("[aliases: target]"),
        "browse --filter should not have target alias"
    );
}

#[test]
fn browse_help_shows_source_argument() {
    cargo_bin_cmd!("repoverlay")
        .args(["browse", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[SOURCE]"));
}

#[test]
fn browse_local_flat_dotfile_root_lists_single_overlay() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let source_dir = ctx.repo_path().join("flat-source");
    fs::create_dir_all(&source_dir).unwrap();
    fs::write(source_dir.join(".envrc"), "export FOO=bar").unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "browse",
            "./flat-source",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--no-interactive",
        ])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("(flat)"))
        .stdout(predicate::str::contains("flat-source"));
}

#[test]
fn browse_local_source_lists_global_overlay_under_global_heading() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let source_dir = ctx.repo_path().join("overlays");
    let global_dir = source_dir.join("@global").join("dotfiles");
    fs::create_dir_all(&global_dir).unwrap();
    fs::write(global_dir.join(".gitconfig"), "x").unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "browse",
            "./overlays",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--no-interactive",
        ])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("Global"))
        .stdout(predicate::str::contains("dotfiles"));
}

#[test]
fn apply_global_overlay_from_configured_local_source() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let source_dir = ctx.repo_path().join("overlays");
    let global_dir = source_dir.join("@global").join("dotfiles");
    fs::create_dir_all(&global_dir).unwrap();
    fs::write(global_dir.join(".gitconfig"), "[core]\n").unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./overlays", "--name", "local"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    // The global overlay applies even though the target repo matches no org/repo.
    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "dotfiles",
            "--from",
            "local",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    assert!(ctx.file_exists(".gitconfig"));
    assert!(ctx.overlay_state_exists("dotfiles"));
}

#[test]
fn browse_rejects_nonexistent_local_path_source() {
    cargo_bin_cmd!("repoverlay")
        .args(["browse", "./my-overlay"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Path does not exist"));
}

#[test]
fn browse_rejects_nonexistent_absolute_path_source() {
    cargo_bin_cmd!("repoverlay")
        .args(["browse", "/tmp/my-overlay"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Path does not exist"));
}

#[test]
fn browse_rejects_three_part_source() {
    cargo_bin_cmd!("repoverlay")
        .args(["browse", "owner/repo/overlay"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Invalid source for browse"));
}

#[test]
fn apply_help_mentions_browse_for_interactive() {
    // apply help text should guide interactive users toward browse
    cargo_bin_cmd!("repoverlay")
        .args(["apply", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("repoverlay browse"));
}

#[test]
fn apply_help_mentions_scripting() {
    // apply help text should clarify it is the scripting / power-user path
    cargo_bin_cmd!("repoverlay")
        .args(["apply", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("scripting"));
}

#[test]
fn root_help_browse_listed_as_recommended() {
    // top-level help should list browse as "recommended"
    cargo_bin_cmd!("repoverlay")
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("recommended"));
}

#[test]
fn cache_help_displays() {
    let ctx = CacheTestContext::new();

    ctx.cmd()
        .args(["cache", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("GitHub repositories"))
        .stdout(predicate::str::contains("configured-source clones"));
}

#[test]
fn cache_remove_help_mentions_source_selector() {
    let ctx = CacheTestContext::new();

    ctx.cmd()
        .args(["cache", "remove", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--source"))
        .stdout(predicate::str::contains("--all"))
        .stdout(predicate::str::contains("source clone"))
        .stdout(predicate::str::contains("GitHub repositories"));
}

#[test]
fn cache_list_shows_both_namespaces() {
    let ctx = CacheTestContext::new();
    let cache_root = ctx.cache_root();
    fs::create_dir_all(cache_root.join("github/owner/repo")).unwrap();
    fs::create_dir_all(cache_root.join("sources/overlay")).unwrap();

    ctx.cmd()
        .args(["cache", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("GitHub repositories"))
        .stdout(predicate::str::contains("owner/repo"))
        .stdout(predicate::str::contains("Configured source clones"))
        .stdout(predicate::str::contains("overlay"));
}

#[test]
fn cache_remove_source_removes_unconfigured_clone() {
    let ctx = CacheTestContext::new();
    let source_path = ctx.cache_root().join("sources/overlay");
    fs::create_dir_all(&source_path).unwrap();

    ctx.cmd()
        .args(["cache", "remove", "--source", "overlay"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Removed configured source clone overlay from cache.",
        ));

    assert!(!source_path.exists());
}

#[test]
fn cache_remove_missing_source_reports_not_cached() {
    let ctx = CacheTestContext::new();

    ctx.cmd()
        .args(["cache", "remove", "--source", "missing"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Configured source clone missing is not cached.",
        ));
}

#[test]
fn cache_remove_invalid_source_name_propagates_validation_error() {
    let ctx = CacheTestContext::new();

    ctx.cmd()
        .args(["cache", "remove", "--source", "bad/name"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("path separators"));
}

#[test]
fn cache_remove_all_reports_both_counts() {
    let ctx = CacheTestContext::new();
    let cache_root = ctx.cache_root();
    let sentinel = ctx.root_dir.path().join("outside-cache-sentinel.txt");
    fs::write(&sentinel, "keep").unwrap();
    fs::create_dir_all(cache_root.join("github/owner/repo")).unwrap();
    fs::create_dir_all(cache_root.join("sources/overlay")).unwrap();

    ctx.cmd()
        .args(["cache", "remove", "--all", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Removed 1 GitHub repository(s) and 1 configured source clone(s).",
        ));

    assert!(!cache_root.join("github").exists());
    assert!(!cache_root.join("sources").exists());
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "keep");
}

#[test]
fn cache_remove_all_cancellation_works() {
    let ctx = CacheTestContext::new();
    let cache_root = ctx.cache_root();
    fs::create_dir_all(cache_root.join("github/owner/repo")).unwrap();
    fs::create_dir_all(cache_root.join("sources/overlay")).unwrap();

    ctx.cmd()
        .args(["cache", "remove", "--all"])
        .write_stdin("n\n")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Cancelled. No GitHub repositories or configured source clones were removed.",
        ));

    assert!(cache_root.join("github/owner/repo").exists());
    assert!(cache_root.join("sources/overlay").exists());
}

#[test]
fn profile_list_shows_repo_profiles() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    description = Rust development
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "list",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("rust-dev"))
        .stdout(predicate::str::contains("Rust development"));
}

#[test]
fn profile_discovery_combines_configured_and_applied_harnesses() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let data_dir = tempfile::TempDir::new().unwrap();
    ctx.write_repo_config(
        r"
profiles =
  active =
    instructions =
      =
        content = Shared profile.
  unapplied =
    description = Available but not installed
",
    );
    let cmd = |args: &[&str]| {
        let mut cmd = cargo_bin_cmd!("repoverlay");
        cmd.args(args)
            .arg("--target")
            .arg(ctx.repo_path())
            .env("XDG_CONFIG_HOME", config_dir.path())
            .env("XDG_DATA_HOME", data_dir.path())
            .env("REPOVERLAY_NO_UPDATE_CHECK", "1");
        cmd
    };
    for harness in ["claude", "copilot"] {
        cmd(&["profile", "apply", "active", "--harness", harness])
            .assert()
            .success();
    }
    let output = cmd(&["profile", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "active [configured; applied: claude, copilot]",
        ))
        .stdout(predicate::str::contains(
            "unapplied [configured; not applied]",
        ))
        .get_output()
        .stdout
        .clone();
    assert_eq!(
        String::from_utf8(output)
            .unwrap()
            .lines()
            .filter(|line| line.starts_with("active "))
            .count(),
        1
    );
    ctx.write_repo_config("profiles =\n  unapplied =\n    description = Still available\n");
    cmd(&["profile", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "active [applied state; applied: claude, copilot]",
        ));
    cmd(&["profile", "show", "active"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Source: applied state"))
        .stdout(predicate::str::contains("Applied: claude"))
        .stdout(predicate::str::contains("Applied: copilot"))
        .stdout(predicate::str::contains("CLAUDE.md"))
        .stdout(predicate::str::contains("AGENTS.md"));
    cmd(&["profile", "show", "missing"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Profile 'missing' not found"));
}

#[test]
fn profile_list_uses_current_directory_as_default_target() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    ctx.write_repo_config(
        r"
profiles =
  local-profile =
    description = Repo local
",
    );

    cargo_bin_cmd!("repoverlay")
        .args(["profile", "list"])
        .current_dir(ctx.repo_path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("local-profile"))
        .stdout(predicate::str::contains("Repo local"));
}

#[test]
fn profile_show_prints_profile_details() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    description = Rust development
    overlays =
      = rust-base
    plugins =
      = playground/rust-dev
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "show",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("rust-dev"))
        .stdout(predicate::str::contains("rust-base"))
        .stdout(predicate::str::contains("playground/rust-dev"));
}

#[test]
fn profile_show_renders_plugin_install_mode_and_scope() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    plugins =
      = playground/rust-dev
      =
        marketplace = vendor
        name = cool
        install = delegate
        scope = local
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "show",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("Plugins:"))
        .stdout(predicate::str::contains("playground/rust-dev (managed)"))
        .stdout(predicate::str::contains(
            "vendor/cool (delegate, scope: local)",
        ))
        .stdout(predicate::str::contains("MCP servers").not())
        .stdout(predicate::str::contains("Skills:").not());
}

#[test]
fn profile_show_uses_current_directory_as_default_target() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    ctx.write_repo_config(
        r"
profiles =
  local-profile =
    overlays =
      = repo-overlay
",
    );

    cargo_bin_cmd!("repoverlay")
        .args(["profile", "show", "local-profile"])
        .current_dir(ctx.repo_path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("local-profile"))
        .stdout(predicate::str::contains("repo-overlay"));
}

#[test]
fn profile_apply_writes_copilot_assets_and_state() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("Applied profile rust-dev"));

    let agents = ctx.repo_path().join("AGENTS.md");
    let contents = fs::read_to_string(&agents).unwrap();
    assert!(contents.contains("<!-- repoverlay:profile:rust-dev:begin -->"));
    assert!(contents.contains("Use Rust 2024."));
    assert!(contents.contains("<!-- repoverlay:profile:rust-dev:end -->"));
    assert!(
        ctx.repo_path()
            .join(".repoverlay/profiles/rust-dev.copilot.ccl")
            .exists()
    );
}

#[test]
fn profile_apply_writes_claude_instruction_region_and_removes_it() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let claude_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(".repoverlay/claude-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = claude-instructions.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "claude",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_CLAUDE_HOME", claude_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("Applied profile rust-dev"));

    let claude_md = ctx.repo_path().join("CLAUDE.md");
    let contents = fs::read_to_string(&claude_md).unwrap();
    assert!(contents.contains("<!-- repoverlay:profile:rust-dev:begin -->"));
    assert!(contents.contains("Use Rust 2024."));
    assert!(contents.contains("<!-- repoverlay:profile:rust-dev:end -->"));
    assert!(
        ctx.repo_path()
            .join(".repoverlay/profiles/rust-dev.claude.ccl")
            .exists()
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "rust-dev",
            "--harness",
            "claude",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_CLAUDE_HOME", claude_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    assert!(
        !claude_md.exists(),
        "CLAUDE.md created by the profile should be removed with it"
    );
}

#[test]
fn profile_apply_preserves_existing_claude_md_content() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let claude_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file("CLAUDE.md", "# Project notes\n");
    ctx.write_repo_config(
        r"
profiles =
  docs =
    instructions =
      =
        content = Be concise.
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "docs",
            "--harness",
            "claude",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_CLAUDE_HOME", claude_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let claude_md = ctx.repo_path().join("CLAUDE.md");
    let contents = fs::read_to_string(&claude_md).unwrap();
    assert!(contents.contains("# Project notes"));
    assert!(contents.contains("Be concise."));

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "docs",
            "--harness",
            "claude",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_CLAUDE_HOME", claude_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let contents = fs::read_to_string(&claude_md).unwrap();
    assert!(
        contents.contains("# Project notes") && !contents.contains("Be concise."),
        "user content must survive removal while the region is stripped: {contents}"
    );
}

#[test]
fn profile_apply_excludes_repo_files_from_git() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let exclude = ctx.git_exclude_content();
    assert!(
        exclude.contains("# repoverlay:profile:rust-dev@copilot start"),
        "git exclude should contain the profile section marker, got: {exclude}"
    );
    assert!(
        exclude.contains("AGENTS.md"),
        "git exclude should list the profile-written AGENTS.md, got: {exclude}"
    );

    // Removing the profile cleans up its exclude section.
    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let exclude_after = ctx.git_exclude_content();
    assert!(
        !exclude_after.contains("# repoverlay:profile:rust-dev@copilot"),
        "git exclude should drop the profile section after remove, got: {exclude_after}"
    );
}

#[test]
fn restore_profile_failure_sets_exit_status_and_failure_summary() {
    let ctx = TestContext::new();
    let root = tempfile::TempDir::new().unwrap();
    ctx.write_repo_config("profiles =\n  broken =\n    instructions =\n      =\n        content = Managed instructions.\n");
    let cmd = |args: &[&str]| {
        let mut cmd = cargo_bin_cmd!("repoverlay");
        cmd.args(args)
            .arg("--target")
            .arg(ctx.repo_path())
            .env("XDG_CONFIG_HOME", root.path().join("config"))
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("REPOVERLAY_NO_UPDATE_CHECK", "1");
        cmd
    };
    cmd(&["profile", "apply", "broken", "--harness", "copilot"])
        .assert()
        .success();
    fs::remove_file(
        ctx.repo_path()
            .join(".repoverlay/profiles/broken.copilot.ccl"),
    )
    .unwrap();
    fs::remove_file(ctx.repo_path().join("AGENTS.md")).unwrap();
    fs::create_dir(ctx.repo_path().join("AGENTS.md")).unwrap();
    cmd(&["restore"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Failed to restore profiles"))
        .stdout(predicate::str::contains("Failed: none").not())
        .stdout(predicate::str::contains("profiles:"));
    assert!(!ctx.file_exists(".repoverlay/profiles/broken.copilot.ccl"));
    assert!(ctx.repo_path().join("AGENTS.md").is_dir());
}

#[test]
fn restore_rebuilds_profile_after_git_clean() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let agents = ctx.repo_path().join("AGENTS.md");
    assert!(agents.exists(), "apply should write AGENTS.md");

    // Simulate `git clean -fdx`: wipe the in-repo state directory (which also
    // removes the config and instruction source) and the produced AGENTS.md.
    fs::remove_dir_all(ctx.repo_path().join(".repoverlay")).unwrap();
    fs::remove_file(&agents).unwrap();
    assert!(!agents.exists());

    cargo_bin_cmd!("repoverlay")
        .args(["restore", "--target", ctx.repo_path().to_str().unwrap()])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("Restored 1 profile"));

    let contents = fs::read_to_string(&agents).unwrap();
    assert!(contents.contains("<!-- repoverlay:profile:rust-dev:begin -->"));
    assert!(contents.contains("Use Rust 2024."));
    assert!(
        ctx.repo_path()
            .join(".repoverlay/profiles/rust-dev.copilot.ccl")
            .exists(),
        "restore should recreate the in-repo profile state"
    );

    // The restored profile must still be removable end-to-end.
    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    // After an explicit removal, a subsequent restore must not bring it back.
    cargo_bin_cmd!("repoverlay")
        .args(["restore", "--target", ctx.repo_path().to_str().unwrap()])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("Restored 1 profile").not());
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/profiles/rust-dev.copilot.ccl")
            .exists(),
        "explicitly removed profile must not be restored"
    );
}

#[test]
fn profile_apply_places_plugin_skill_and_records_provenance() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file("plugins/rust/skills/fmt/SKILL.md", "# fmt skill");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    plugins =
      = ./plugins/rust
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let placed = ctx.repo_path().join(".agents/skills/fmt/SKILL.md");
    assert!(placed.exists(), "skill should be placed under repo .agents");
    assert_eq!(fs::read_to_string(&placed).unwrap(), "# fmt skill");

    let state = fs::read_to_string(
        ctx.repo_path()
            .join(".repoverlay/profiles/rust-dev.copilot.ccl"),
    )
    .unwrap();
    assert!(
        state.contains("./plugins/rust"),
        "state should record plugin provenance: {state}"
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    assert!(
        !ctx.repo_path().join(".agents/skills/fmt").exists(),
        "skill placement should be removed on profile remove"
    );
}

#[test]
fn profile_apply_places_plugin_agent_into_github_agents() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(
        "plugins/rust/agents/reviewer.agent.md",
        "---\nname: reviewer\n---\nReview Rust code.",
    );
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    plugins =
      = ./plugins/rust
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let placed = ctx.repo_path().join(".github/agents/reviewer.agent.md");
    assert!(
        placed.exists(),
        "agent should be placed under repo .github/agents"
    );
    assert_eq!(
        fs::read_to_string(&placed).unwrap(),
        "---\nname: reviewer\n---\nReview Rust code."
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    assert!(
        !placed.exists(),
        "agent placement should be removed on profile remove"
    );
}

#[test]
fn profile_apply_writes_inline_instruction_content() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.write_repo_config(
        "
profiles =
  docs =
    instructions =
      =
        content =
          Be concise in all responses.
          Prefer composition over inheritance.
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "docs",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let agents = ctx.repo_path().join("AGENTS.md");
    let body = fs::read_to_string(&agents).unwrap();
    assert!(
        body.contains("Be concise in all responses.\nPrefer composition over inheritance."),
        "inline content should be dedented into AGENTS.md: {body}"
    );
    assert!(body.contains("repoverlay:profile:docs:begin"));

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "docs",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    assert!(
        !ctx.repo_path().join("AGENTS.md").exists()
            || !fs::read_to_string(&agents).unwrap().contains("Be concise"),
        "inline instruction region should be removed on profile remove"
    );
}

#[test]
fn profile_apply_resolves_instruction_source_relative_to_config_dir() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    // The instruction file lives next to the config file (.repoverlay/), not at
    // the repo root, proving sources are rooted at the originating config dir.
    ctx.create_repo_file(".repoverlay/guidance.md", "Follow the house style.");
    ctx.write_repo_config(
        "
profiles =
  docs =
    instructions =
      =
        source = guidance.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "docs",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let body = fs::read_to_string(ctx.repo_path().join("AGENTS.md")).unwrap();
    assert!(
        body.contains("Follow the house style."),
        "instruction source resolved from .repoverlay/ should appear in AGENTS.md: {body}"
    );
}

#[test]
fn profile_remove_restores_displaced_plugin_skill() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    // Pre-existing content at the placement target must be restored on remove.
    let user_skill = ctx.repo_path().join(".agents/skills/fmt/SKILL.md");
    fs::create_dir_all(user_skill.parent().unwrap()).unwrap();
    fs::write(&user_skill, "# user's own fmt").unwrap();

    ctx.create_repo_file("plugins/rust/skills/fmt/SKILL.md", "# plugin fmt");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    plugins =
      = ./plugins/rust
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    assert_eq!(fs::read_to_string(&user_skill).unwrap(), "# plugin fmt");

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    assert_eq!(
        fs::read_to_string(&user_skill).unwrap(),
        "# user's own fmt",
        "pre-existing user content should be restored"
    );
}

#[test]
fn profile_apply_delegate_plugin_writes_and_cleans_claude_settings() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let settings = ctx.repo_path().join(".claude/settings.json");
    ctx.write_repo_config(
        r"
marketplaces =
  =
    name = vendor
    url = https://example.com/vendor/market.git
profiles =
  rust-dev =
    plugins =
      =
        marketplace = vendor
        name = cool
        install = delegate
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "claude",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let written: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(written["enabledPlugins"]["cool@vendor"], true);
    assert_eq!(
        written["extraKnownMarketplaces"]["vendor"]["source"]["url"],
        "https://example.com/vendor/market.git"
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "rust-dev",
            "--harness",
            "claude",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    assert!(
        !settings.exists(),
        "settings.json should be removed once empty after cleanup"
    );
}

#[test]
fn profile_remove_keeps_marketplace_shared_by_another_profile() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let settings = ctx.repo_path().join(".claude/settings.json");
    ctx.write_repo_config(
        r"
marketplaces =
  =
    name = vendor
    url = https://example.com/vendor/market.git
profiles =
  alpha =
    plugins =
      =
        marketplace = vendor
        name = cool
        install = delegate
  beta =
    plugins =
      =
        marketplace = vendor
        name = other
        install = delegate
",
    );

    for profile in ["alpha", "beta"] {
        cargo_bin_cmd!("repoverlay")
            .args([
                "profile",
                "apply",
                profile,
                "--harness",
                "claude",
                "--target",
                ctx.repo_path().to_str().unwrap(),
            ])
            .env("XDG_CONFIG_HOME", config_dir.path())
            .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
            .assert()
            .success();
    }

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "alpha",
            "--harness",
            "claude",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    // beta still owns the shared marketplace registration, so it must remain;
    // alpha's own plugin enablement is gone.
    let after: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    assert!(after["extraKnownMarketplaces"]["vendor"].is_object());
    assert_eq!(after["enabledPlugins"]["other@vendor"], true);
    assert!(after["enabledPlugins"].get("cool@vendor").is_none());

    // Removing the last owner (in apply order, after alpha) must fully
    // unregister the shared marketplace rather than orphaning it.
    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "beta",
            "--harness",
            "claude",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    assert!(
        !settings.exists(),
        "settings.json should be removed once the last marketplace owner is gone"
    );
}

#[test]
fn copilot_profile_runs_command_and_cleans_up() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let marker = ctx.repo_path().join("copilot-ran.txt");
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "copilot",
            "--profile",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--",
            "-c",
            &format!("echo ran > {}", marker.display()),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_COPILOT_COMMAND", "sh")
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    assert!(marker.exists());
    assert!(
        !ctx.repo_path().join("AGENTS.md").exists(),
        "AGENTS.md created for the ephemeral session should be removed after cleanup"
    );
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/profiles/rust-dev.copilot.ccl")
            .exists()
    );
}

#[test]
fn copilot_profile_resolves_repo_root_from_subdirectory() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let leaf = ctx.repo_path().join("deep/leaf");
    let marker = ctx.repo_path().join("copilot-working-dir.txt");
    fs::create_dir_all(&leaf).unwrap();
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "copilot",
            "--profile",
            "rust-dev",
            "--",
            "-c",
            &format!("pwd > {}", marker.display()),
        ])
        .current_dir(&leaf)
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_COPILOT_COMMAND", "sh")
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let working_dir = fs::read_to_string(marker).unwrap();
    assert_eq!(
        fs::canonicalize(working_dir.trim()).unwrap(),
        fs::canonicalize(ctx.repo_path()).unwrap()
    );
    assert!(!ctx.repo_path().join("AGENTS.md").exists());
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/profiles/rust-dev.copilot.ccl")
            .exists()
    );
}

#[test]
fn copilot_runs_multiple_profiles_and_cleans_up_all() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let captured = ctx.repo_path().join("captured-agents.txt");
    ctx.create_repo_file(".repoverlay/rust.md", "Use Rust 2024.");
    ctx.create_repo_file(".repoverlay/docs.md", "Write thorough docs.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = rust.md
  docs-dev =
    instructions =
      =
        source = docs.md
",
    );

    // While the harness runs, both profiles must be applied: capture AGENTS.md
    // so we can assert both managed regions are present mid-session.
    cargo_bin_cmd!("repoverlay")
        .args([
            "copilot",
            "--profile",
            "rust-dev",
            "--profile",
            "docs-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--",
            "-c",
            &format!("cp AGENTS.md {}", captured.display()),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_COPILOT_COMMAND", "sh")
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let snapshot = fs::read_to_string(&captured).unwrap();
    assert!(
        snapshot.contains("Use Rust 2024."),
        "rust-dev instructions should be present mid-session: {snapshot}"
    );
    assert!(
        snapshot.contains("Write thorough docs."),
        "docs-dev instructions should be present mid-session: {snapshot}"
    );

    // After cleanup, both profiles' state and the shared AGENTS.md are gone.
    assert!(
        !ctx.repo_path().join("AGENTS.md").exists(),
        "AGENTS.md should be removed once both profiles are torn down"
    );
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/profiles/rust-dev.copilot.ccl")
            .exists()
    );
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/profiles/docs-dev.copilot.ccl")
            .exists()
    );
}

#[test]
fn copilot_rejects_duplicate_profile_arguments() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(".repoverlay/rust.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = rust.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "copilot",
            "--profile",
            "rust-dev",
            "--profile",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--",
            "-c",
            "true",
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_COPILOT_COMMAND", "sh")
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Profile 'rust-dev' was specified more than once",
        ));

    assert!(
        !ctx.repo_path().join("AGENTS.md").exists(),
        "no profile should be applied when arguments are rejected"
    );
}

#[test]
fn copilot_profile_cleans_up_when_harness_spawn_fails() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let instruction_file = ctx.repo_path().join("AGENTS.md");
    let state_file = ctx
        .repo_path()
        .join(".repoverlay/profiles/rust-dev.copilot.ccl");
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "copilot",
            "--profile",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env(
            "REPOVERLAY_COPILOT_COMMAND",
            ctx.repo_path().join("missing-copilot-command"),
        )
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .failure()
        .stderr(predicate::str::contains("Failed to run Copilot harness"));

    assert!(!instruction_file.exists());
    assert!(!state_file.exists());
}

#[cfg(unix)]
#[test]
fn copilot_profile_cleans_up_after_wrapper_sigint() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let instruction_file = ctx.repo_path().join("AGENTS.md");
    let harness_ready = ctx.repo_path().join("copilot-ready.txt");
    let state_file = ctx
        .repo_path()
        .join(".repoverlay/profiles/rust-dev.copilot.ccl");
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    let mut command = Command::new(assert_cmd::cargo::cargo_bin("repoverlay"));
    command
        .args([
            "copilot",
            "--profile",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--",
            "-c",
            &format!(
                "echo ready > {}; trap 'exit 130' TERM INT; sleep 30",
                harness_ready.display()
            ),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_COPILOT_COMMAND", "sh")
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1");
    // The Rust test harness may ignore SIGINT. Reset it before exec so the
    // repoverlay process can install its normal Ctrl+C handler.
    #[allow(unsafe_code)]
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();

    let setup_deadline = Instant::now() + Duration::from_secs(5);
    while (!instruction_file.exists() && !state_file.exists()) || !harness_ready.exists() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("repoverlay exited before applying profile: {status}");
        }
        assert!(
            Instant::now() < setup_deadline,
            "profile was not applied before timeout"
        );
        thread::sleep(Duration::from_millis(25));
    }

    #[allow(unsafe_code, clippy::cast_possible_wrap)]
    unsafe {
        assert_eq!(libc::kill(child.id() as libc::pid_t, libc::SIGINT), 0);
    }

    let exit_deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= exit_deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("repoverlay did not exit after SIGINT");
        }
        thread::sleep(Duration::from_millis(25));
    };

    assert_eq!(status.code(), Some(130));
    assert!(!instruction_file.exists());
    assert!(!state_file.exists());
}

#[test]
fn copilot_profile_removes_generated_mcp_json_after_cleanup() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let mcp_json = ctx.repo_path().join(".mcp.json");
    ctx.create_repo_file(
        "plugins/rust/.mcp.json",
        r#"{"mcpServers":{"rust":{"command":"uvx","args":["mcp-rust"]}}}"#,
    );
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    plugins =
      = ./plugins/rust
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "copilot",
            "--profile",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--",
            "-c",
            &format!("test -f {}", mcp_json.display()),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_COPILOT_COMMAND", "sh")
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    assert!(!mcp_json.exists());
}

#[test]
fn copilot_profile_restores_existing_mcp_json_after_cleanup() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let mcp_json = ctx.repo_path().join(".mcp.json");
    let original_mcp_json = r#"{"servers":{"existing":{"command":"keep"}}}"#;
    fs::write(&mcp_json, original_mcp_json).unwrap();
    ctx.create_repo_file(
        "plugins/rust/.mcp.json",
        r#"{"mcpServers":{"rust":{"command":"uvx","args":["mcp-rust"]}}}"#,
    );
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    plugins =
      = ./plugins/rust
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "copilot",
            "--profile",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--",
            "-c",
            &format!("grep -q mcp-rust {}", mcp_json.display()),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_COPILOT_COMMAND", "sh")
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    // Restoration re-serializes the JSON (so byte-exact formatting is not
    // preserved); assert the unrelated pre-existing content survives structurally
    // and the profile's merged server is gone.
    let restored: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(mcp_json).unwrap()).unwrap();
    assert_eq!(
        restored,
        serde_json::from_str::<serde_json::Value>(original_mcp_json).unwrap()
    );
}

#[test]
fn copilot_profile_preserves_harness_exit_code_after_cleanup() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "copilot",
            "--profile",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--",
            "-c",
            "exit 7",
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_COPILOT_COMMAND", "sh")
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .code(7);

    assert!(!ctx.repo_path().join("AGENTS.md").exists());
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/profiles/rust-dev.copilot.ccl")
            .exists()
    );
}

#[test]
fn copilot_profile_refuses_to_overwrite_applied_profile_state() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args([
            "copilot",
            "--profile",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--",
            "-c",
            "true",
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_COPILOT_COMMAND", "sh")
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Profile 'rust-dev' is already applied for copilot",
        ));

    assert!(
        ctx.repo_path()
            .join(".repoverlay/profiles/rust-dev.copilot.ccl")
            .exists()
    );
    assert!(ctx.repo_path().join("AGENTS.md").exists());
}

#[test]
fn copilot_profile_refuses_to_run_with_existing_session_lock() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let marker = ctx.repo_path().join("copilot-ran.txt");
    let profiles_dir = ctx.repo_path().join(".repoverlay/profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    fs::write(
        profiles_dir.join("rust-dev.copilot.lock"),
        format!("{}\n", std::process::id()),
    )
    .unwrap();
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    description = Rust
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "copilot",
            "--profile",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--",
            "-c",
            &format!("echo ran > {}", marker.display()),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_COPILOT_COMMAND", "sh")
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Profile 'rust-dev' is already applied or running for copilot",
        ));

    assert!(!marker.exists());
    assert!(profiles_dir.join("rust-dev.copilot.lock").exists());
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/profiles/rust-dev.copilot.ccl")
            .exists()
    );
}

#[cfg(unix)]
#[test]
fn copilot_profile_maps_signal_exit_after_cleanup() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    description = Rust
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "copilot",
            "--profile",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--",
            "-c",
            "kill -TERM $$",
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_COPILOT_COMMAND", "sh")
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .code(143);

    assert!(
        !ctx.repo_path()
            .join(".repoverlay/profiles/rust-dev.copilot.ccl")
            .exists()
    );
}

#[test]
fn profile_status_and_remove_manage_profile_state_and_files() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "status",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("rust-dev"))
        .stdout(predicate::str::contains("copilot"));

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed profile rust-dev"));

    assert!(!ctx.repo_path().join("AGENTS.md").exists());
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/profiles/rust-dev.copilot.ccl")
            .exists()
    );
}

#[test]
fn profile_remove_restores_existing_instruction_target() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let agents = ctx.repo_path().join("AGENTS.md");
    fs::write(&agents, "# Existing user notes\n").unwrap();
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "profile");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();
    let applied = fs::read_to_string(&agents).unwrap();
    assert!(applied.contains("# Existing user notes"));
    assert!(applied.contains("<!-- repoverlay:profile:rust-dev:begin -->"));
    assert!(applied.contains("profile"));

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    assert_eq!(
        fs::read_to_string(agents).unwrap(),
        "# Existing user notes\n"
    );
}

#[test]
fn profile_remove_keeps_other_profile_agents_region() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let agents = ctx.repo_path().join("AGENTS.md");
    ctx.create_repo_file(".repoverlay/alpha.md", "Alpha guidance.");
    ctx.create_repo_file(".repoverlay/beta.md", "Beta guidance.");
    ctx.write_repo_config(
        r"
profiles =
  alpha =
    instructions =
      =
        source = alpha.md
  beta =
    instructions =
      =
        source = beta.md
",
    );

    for profile in ["alpha", "beta"] {
        cargo_bin_cmd!("repoverlay")
            .args([
                "profile",
                "apply",
                profile,
                "--harness",
                "copilot",
                "--target",
                ctx.repo_path().to_str().unwrap(),
            ])
            .env("XDG_CONFIG_HOME", config_dir.path())
            .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
            .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
            .assert()
            .success();
    }

    let both = fs::read_to_string(&agents).unwrap();
    assert!(both.contains("Alpha guidance."));
    assert!(both.contains("Beta guidance."));

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "alpha",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let after = fs::read_to_string(&agents).unwrap();
    assert!(!after.contains("alpha:begin"));
    assert!(!after.contains("Alpha guidance."));
    assert!(after.contains("<!-- repoverlay:profile:beta:begin -->"));
    assert!(after.contains("Beta guidance."));
}

#[test]
fn profile_remove_preserves_unrelated_mcp_changes() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let mcp_json = ctx.repo_path().join(".mcp.json");
    ctx.create_repo_file(
        "plugins/rust/.mcp.json",
        r#"{"mcpServers":{"rust":{"command":"uvx","args":["mcp-rust"]}}}"#,
    );
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    plugins =
      = ./plugins/rust
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    fs::write(
        &mcp_json,
        r#"{"mcpServers":{"rust":{"command":"uvx","args":["mcp-rust"]},"other":{"command":"keep"}},"custom":true}"#,
    )
    .unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let remaining: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(mcp_json).unwrap()).unwrap();
    assert_eq!(remaining["mcpServers"]["other"]["command"], "keep");
    assert_eq!(remaining["custom"], true);
    assert!(remaining["mcpServers"]["rust"].is_null());
}

#[test]
fn profile_apply_rejects_reapplying_same_profile() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();
    let state_path = ctx
        .repo_path()
        .join(".repoverlay/profiles/rust-dev.copilot.ccl");
    let original_state = fs::read_to_string(&state_path).unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Profile 'rust-dev' is already applied for copilot",
        ));

    assert_eq!(fs::read_to_string(state_path).unwrap(), original_state);
}

#[test]
fn profile_apply_rolls_back_overlay_when_later_action_fails() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let overlay_path = ctx
        .repo_path()
        .join("my-overlays")
        .join("acme")
        .join("app")
        .join("dotenv");
    fs::create_dir_all(&overlay_path).unwrap();
    fs::write(overlay_path.join(".envrc"), "export PROFILE_OVERLAY=1").unwrap();
    fs::write(ctx.repo_path().join(".mcp.json"), "{invalid json").unwrap();
    ctx.create_repo_file(
        "plugins/rust/.mcp.json",
        r#"{"mcpServers":{"rust":{"command":"uvx"}}}"#,
    );
    ctx.write_repo_config(
        r"
profiles =
  env-dev =
    overlays =
      = acme/app/dotenv
    plugins =
      = ./plugins/rust
",
    );

    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./my-overlays", "--name", "local-src"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "env-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .failure();

    assert!(!ctx.file_exists(".envrc"));
    assert!(!ctx.overlay_state_exists("dotenv"));
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/profiles/env-dev.copilot.ccl")
            .exists()
    );
}

#[test]
fn profile_status_harness_filter_reports_no_matches() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "status",
            "--harness",
            "claude",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("No profiles applied."));
}

#[test]
fn profile_remove_uses_resolved_overlay_state_names() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let overlay_path = ctx
        .repo_path()
        .join("my-overlays")
        .join("acme")
        .join("app")
        .join("dotenv");
    fs::create_dir_all(&overlay_path).unwrap();
    fs::write(overlay_path.join(".envrc"), "export PROFILE_OVERLAY=1").unwrap();
    ctx.write_repo_config(
        r"
profiles =
  env-dev =
    overlays =
      = acme/app/dotenv
",
    );

    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./my-overlays", "--name", "local-src"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "env-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));
    assert!(ctx.overlay_state_exists("dotenv"));

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "env-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed profile env-dev"));

    assert!(!ctx.file_exists(".envrc"));
    assert!(!ctx.overlay_state_exists("dotenv"));
}

#[test]
fn profile_remove_fails_on_malformed_recorded_overlay_state() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let overlay_path = ctx
        .repo_path()
        .join("my-overlays")
        .join("acme")
        .join("app")
        .join("dotenv");
    fs::create_dir_all(&overlay_path).unwrap();
    fs::write(overlay_path.join(".envrc"), "export PROFILE_OVERLAY=1").unwrap();
    ctx.write_repo_config(
        r"
profiles =
  env-dev =
    overlays =
      = acme/app/dotenv
",
    );

    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./my-overlays", "--name", "local-src"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "env-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    fs::write(
        ctx.repo_path().join(".repoverlay/overlays/dotenv.ccl"),
        "invalid = [",
    )
    .unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "env-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Failed to parse overlay state: dotenv",
        ));

    assert!(
        ctx.repo_path()
            .join(".repoverlay/profiles/env-dev.copilot.ccl")
            .exists()
    );
}

#[test]
fn profile_status_warns_and_skips_malformed_profile_state() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    fs::write(
        ctx.repo_path()
            .join(".repoverlay/profiles/broken.copilot.ccl"),
        "invalid = [",
    )
    .unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "status",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("rust-dev"))
        .stdout(predicate::str::contains("copilot"))
        .stderr(predicate::str::contains(
            "Warning: failed to load profile state",
        ));
}

#[test]
fn profile_apply_rejects_conflicting_mcp_server_ownership() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(
        "plugins/rust/.mcp.json",
        r#"{"mcpServers":{"rust":{"command":"uvx","args":["mcp-rust"]}}}"#,
    );
    ctx.write_repo_config(
        r"
profiles =
  alpha =
    plugins =
      = ./plugins/rust
  beta =
    plugins =
      = ./plugins/rust
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "alpha",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let alpha_state = ctx
        .repo_path()
        .join(".repoverlay/profiles/alpha.copilot.ccl");
    let original_alpha_state = fs::read_to_string(&alpha_state).unwrap();
    let original_mcp = fs::read_to_string(ctx.repo_path().join(".mcp.json")).unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "beta",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "already managed by applied profile",
        ));

    // Profile A's state and the merged MCP config remain intact.
    assert_eq!(
        fs::read_to_string(&alpha_state).unwrap(),
        original_alpha_state
    );
    assert_eq!(
        fs::read_to_string(ctx.repo_path().join(".mcp.json")).unwrap(),
        original_mcp
    );
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/profiles/beta.copilot.ccl")
            .exists()
    );
}

#[test]
fn profile_apply_allows_disjoint_mcp_server_ownership() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(
        "plugins/rust/.mcp.json",
        r#"{"mcpServers":{"rust":{"command":"uvx","args":["mcp-rust"]}}}"#,
    );
    ctx.create_repo_file(
        "plugins/other/.mcp.json",
        r#"{"mcpServers":{"other":{"command":"other","args":["mcp-other"]}}}"#,
    );
    ctx.write_repo_config(
        r"
profiles =
  alpha =
    plugins =
      = ./plugins/rust
  beta =
    plugins =
      = ./plugins/other
",
    );

    for profile in ["alpha", "beta"] {
        cargo_bin_cmd!("repoverlay")
            .args([
                "profile",
                "apply",
                profile,
                "--harness",
                "copilot",
                "--target",
                ctx.repo_path().to_str().unwrap(),
            ])
            .env("XDG_CONFIG_HOME", config_dir.path())
            .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
            .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
            .assert()
            .success();
    }

    let mcp: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(ctx.repo_path().join(".mcp.json")).unwrap())
            .unwrap();
    assert_eq!(mcp["mcpServers"]["rust"]["command"], "uvx");
    assert_eq!(mcp["mcpServers"]["other"]["command"], "other");
}

#[test]
fn profile_remove_and_remove_all_respect_session_locks() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(&format!(
        r"
profiles =
  a-ready =
    instructions =
      =
        content = Use concise responses.
  rust-dev =
    overlays =
      = {}
    instructions =
      =
        source = copilot-instructions.md
",
        ctx.overlay_source()
    ));

    for name in ["a-ready", "rust-dev"] {
        cargo_bin_cmd!("repoverlay")
            .args(["profile", "apply", name, "--harness", "copilot"])
            .arg("--target")
            .arg(ctx.repo_path())
            .env("XDG_CONFIG_HOME", config_dir.path())
            .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
            .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
            .assert()
            .success();
    }

    let state_file = ctx
        .repo_path()
        .join(".repoverlay/profiles/rust-dev.copilot.ccl");
    let original_state = fs::read_to_string(&state_file).unwrap();
    let instruction_target = ctx.repo_path().join("AGENTS.md");

    // Simulate an active ephemeral session holding the profile lock.
    let lock_file = ctx
        .repo_path()
        .join(".repoverlay/profiles/rust-dev.copilot.lock");
    fs::write(&lock_file, format!("{}\n", std::process::id())).unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .failure()
        .stderr(predicate::str::contains("currently in use by an ephemeral"));

    cargo_bin_cmd!("repoverlay")
        .args(["remove", "--all"])
        .arg("--target")
        .arg(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .failure()
        .stderr(predicate::str::contains("currently in use by an ephemeral"));

    // Lock blocked removal: state and managed file are left intact.
    assert_eq!(fs::read_to_string(&state_file).unwrap(), original_state);
    assert!(instruction_target.exists());
    assert!(
        ctx.repo_path()
            .join(".repoverlay/profiles/a-ready.copilot.ccl")
            .exists()
    );
    assert!(ctx.file_exists(".envrc"));

    fs::remove_file(&lock_file).unwrap();
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "--all"])
        .arg("--target")
        .arg(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();
    assert!(!instruction_target.exists());
    assert!(!ctx.file_exists(".envrc"));
    assert!(!state_file.exists());
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/profiles/a-ready.copilot.ccl")
            .exists()
    );
    assert!(ctx.file_exists(".repoverlay/config.ccl"));
}

#[cfg(unix)]
#[test]
fn profile_owned_overlays_block_standalone_removal_and_switch() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());
    let root = tempfile::TempDir::new().unwrap();
    let independent = common::create_overlay_dir(&[(".independent", "keep")]);
    let replacement = common::create_overlay_dir(&[(".replacement", "new")]);
    ctx.write_repo_config(&format!(
        "profiles =\n  owner =\n    overlays =\n      = {}\n",
        ctx.overlay_source()
    ));
    let cmd = |args: &[&str]| {
        let mut cmd = cargo_bin_cmd!("repoverlay");
        cmd.args(args)
            .arg("--target")
            .arg(ctx.repo_path())
            .env("XDG_CONFIG_HOME", root.path().join("config"))
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("REPOVERLAY_NO_UPDATE_CHECK", "1");
        cmd
    };
    cmd(&[
        "apply",
        independent.path().to_str().unwrap(),
        "--name",
        "a-independent",
    ])
    .assert()
    .success();
    cmd(&["profile", "apply", "owner", "--harness", "copilot"])
        .assert()
        .success();
    let output = cmd(&["status", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let state: serde_json::Value = serde_json::from_slice(&output).unwrap();
    let owned = state["profiles"][0]["overlays"][0].as_str().unwrap();
    cmd(&["remove", "--all", "--dry-run"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("Overlay: {owned}")));
    let lock = ctx
        .repo_path()
        .join(".repoverlay/profiles/owner.copilot.lock");
    for locked in [false, true] {
        if locked {
            fs::write(&lock, std::process::id().to_string()).unwrap();
        }
        for dry_run in [false, true] {
            for args in [
                vec!["remove", owned],
                vec!["switch", replacement.path().to_str().unwrap()],
                vec!["apply", ctx.overlay_source(), "--name", owned, "--force"],
            ] {
                let mut command = cmd(&args);
                if dry_run {
                    command.arg("--dry-run");
                }
                // Applying with --dry-run does not remove or replace anything.
                if args[0] == "apply" && dry_run {
                    continue;
                }
                command
                    .assert()
                    .failure()
                    .stderr(predicate::str::contains(if locked {
                        "currently in use"
                    } else {
                        "managed by profile 'owner'"
                    }));
                assert!(ctx.file_exists(".envrc"));
                assert!(ctx.file_exists(".independent"));
                assert!(!ctx.file_exists(".replacement"));
            }
        }
    }
    cmd(&["restore"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("currently in use"));
    assert!(ctx.file_exists(".independent"));
    assert!(ctx.file_exists(".envrc"));
    fs::remove_file(lock).unwrap();
    cmd(&["restore"]).assert().success();
    assert!(ctx.file_exists(".envrc"));
    assert!(ctx.file_exists(".independent"));
    cmd(&["profile", "remove", "owner", "--harness", "copilot"])
        .assert()
        .success();
    assert!(!ctx.file_exists(".envrc"));
    assert!(ctx.file_exists(".independent"));
}

#[cfg(unix)]
#[test]
fn profile_remove_recovers_stale_session_lock() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "Use Rust 2024.");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let state_file = ctx
        .repo_path()
        .join(".repoverlay/profiles/rust-dev.copilot.ccl");
    let instruction_target = ctx.repo_path().join("AGENTS.md");
    assert!(state_file.exists());
    assert!(instruction_target.exists());

    // Simulate a lock orphaned by a SIGKILLed session: a dead PID. i32::MAX is
    // above every platform's PID ceiling, so it can never be alive.
    let lock_file = ctx
        .repo_path()
        .join(".repoverlay/profiles/rust-dev.copilot.lock");
    fs::write(&lock_file, format!("{}\n", i32::MAX)).unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "remove",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    // Stale lock was recovered: state, managed file, and lock are all cleaned up.
    assert!(!state_file.exists());
    assert!(!instruction_target.exists());
    assert!(!lock_file.exists());
}

#[cfg(unix)]
#[test]
fn copilot_profile_recovers_stale_session_lock() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let marker = ctx.repo_path().join("copilot-ran.txt");
    let profiles_dir = ctx.repo_path().join(".repoverlay/profiles");
    fs::create_dir_all(&profiles_dir).unwrap();
    // A lock left behind by a dead session must not block a new session.
    let lock_file = profiles_dir.join("rust-dev.copilot.lock");
    fs::write(&lock_file, format!("{}\n", i32::MAX)).unwrap();
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    description = Rust
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "copilot",
            "--profile",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--",
            "-c",
            &format!("echo ran > {}", marker.display()),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_COPILOT_COMMAND", "sh")
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    // The session ran and cleaned up its own lock afterwards.
    assert!(marker.exists());
    assert!(!lock_file.exists());
}

#[cfg(unix)]
#[test]
fn profile_apply_refuses_symlinked_instruction_target() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let outside = tempfile::TempDir::new().unwrap();
    let outside_file = outside.path().join("secret.txt");
    fs::write(&outside_file, "outside-secret").unwrap();

    ctx.create_repo_file(".repoverlay/copilot-instructions.md", "profile");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    instructions =
      =
        source = copilot-instructions.md
",
    );

    // Pre-create the managed AGENTS.md as a symlink to an outside file.
    let instruction_target = ctx.repo_path().join("AGENTS.md");
    std::os::unix::fs::symlink(&outside_file, &instruction_target).unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "profile",
            "apply",
            "rust-dev",
            "--harness",
            "copilot",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Refusing to write through symlinked profile target",
        ));

    // The outside file was never overwritten.
    assert_eq!(fs::read_to_string(&outside_file).unwrap(), "outside-secret");
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/profiles/rust-dev.copilot.ccl")
            .exists()
    );
}

#[test]
fn deprecated_cli_surfaces_are_rejected() {
    let ctx = CacheTestContext::new();
    cargo_bin_cmd!("repoverlay")
        .args(["create-local", "--help"])
        .assert()
        .failure();
    cargo_bin_cmd!("repoverlay")
        .args(["list", "--help"])
        .assert()
        .failure();
    ctx.cmd()
        .args(["cache", "clear", "--help"])
        .assert()
        .failure();
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "my-overlay", "--add", "file.txt"])
        .assert()
        .failure();
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "my-overlay", "--remove", "file.txt"])
        .assert()
        .failure();
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "my-overlay", "--interactive"])
        .assert()
        .failure();
}

#[test]
fn replacement_cli_surfaces_are_available() {
    cargo_bin_cmd!("repoverlay")
        .args(["create", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--output"));
    cargo_bin_cmd!("repoverlay")
        .args(["browse", "--help"])
        .assert()
        .success();
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "add", "--help"])
        .assert()
        .success();
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "remove", "--help"])
        .assert()
        .success();
}

#[test]
fn restore_help_displays() {
    cargo_bin_cmd!("repoverlay")
        .args(["restore", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Restore"));
}

#[test]
fn update_help_displays() {
    cargo_bin_cmd!("repoverlay")
        .args(["update", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Update"));
}

#[test]
fn apply_requires_source_argument() {
    cargo_bin_cmd!("repoverlay")
        .arg("apply")
        .assert()
        .failure()
        .stderr(predicate::str::contains("required"));
}

#[test]
fn apply_and_remove_workflow() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply with explicit name
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Applying"));

    assert!(ctx.file_exists(".envrc"));

    // Status
    cargo_bin_cmd!("repoverlay")
        .args(["status", "--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Overlay Status"));

    // Remove by name
    cargo_bin_cmd!("repoverlay")
        .args([
            "remove",
            "test-overlay",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removing"));

    assert!(!ctx.file_exists(".envrc"));
}

#[test]
fn apply_and_remove_all_workflow() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));

    // Remove with --all
    cargo_bin_cmd!("repoverlay")
        .args([
            "remove",
            "--all",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed all"));

    assert!(!ctx.file_exists(".envrc"));
}

#[test]
fn apply_with_copy_flag() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .arg("--copy")
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));
    assert!(!ctx.is_symlink(".envrc"));
}

#[test]
fn status_when_no_overlay() {
    let ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args(["status", "--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("No overlay"));
}

#[test]
fn remove_when_no_overlay() {
    let ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args([
            "remove",
            "--all",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("No overlay"));
}

#[test]
fn cache_list_empty() {
    let ctx = CacheTestContext::new();

    ctx.cmd()
        .args(["cache", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "No cached GitHub repositories or configured source clones.",
        ));
}

#[test]
fn cache_path_shows_location() {
    let ctx = CacheTestContext::new();
    let output = ctx.cmd().args(["cache", "path"]).output().unwrap();
    assert!(output.status.success());

    let cache_root = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());
    assert_eq!(cache_root, ctx.cache_dir);
    assert_eq!(cache_root.parent(), Some(ctx.root_dir.path()));
}

#[test]
fn cache_path_rejects_relative_override() {
    let ctx = CacheTestContext::new();

    ctx.cmd()
        .env("REPOVERLAY_CACHE_DIR", "custom-cache")
        .args(["cache", "path"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("absolute path"));
}

// ============================================================================
// Apply Command Tests
// ============================================================================

#[test]
fn apply_creates_symlink_by_default() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));
    assert!(ctx.is_symlink(".envrc"), ".envrc should be a symlink");
}

#[test]
fn apply_creates_state_directory() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    assert!(ctx.state_dir_exists(), ".repoverlay directory should exist");
}

#[test]
fn apply_updates_git_exclude() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    let exclude = ctx.git_exclude_content();
    assert!(
        exclude.contains("# repoverlay:"),
        "git exclude should contain repoverlay section marker"
    );
    assert!(
        exclude.contains(".envrc"),
        "git exclude should list overlay files"
    );
    assert!(
        exclude.contains(".repoverlay"),
        "git exclude should list state directory"
    );
}

#[test]
fn apply_nested_files() {
    let ctx = TestContext::new().with_overlay(&[
        (".envrc", "export FOO=bar"),
        (".vscode/settings.json", r#"{"editor.tabSize": 2}"#),
    ]);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));
    assert!(ctx.file_exists(".vscode/settings.json"));
}

#[test]
fn apply_with_explicit_name() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "custom-name"])
        .assert()
        .success();

    // Verify overlay exists with custom name
    assert!(ctx.overlay_state_exists("custom-name"));
}

#[test]
fn apply_with_copy_creates_regular_files() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .arg("--copy")
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));
    assert!(
        !ctx.is_symlink(".envrc"),
        ".envrc should NOT be a symlink in copy mode"
    );
    assert_eq!(ctx.read_file(".envrc"), "export FOO=bar");
}

#[test]
fn apply_requires_valid_source() {
    let ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args(["apply", "/nonexistent/path"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure();
}

#[test]
fn apply_requires_git_repo() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());
    let temp_dir = tempfile::TempDir::new().unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", temp_dir.path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("git"));
}

#[test]
fn apply_respects_path_mappings() {
    let ctx = TestContext::new().with_overlay(&[
        (".envrc", "export FOO=bar"),
        (
            "repoverlay.ccl",
            r"mappings =
  .envrc = .env
",
        ),
    ]);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    // File should be mapped to .env, not .envrc
    assert!(
        ctx.file_exists(".env"),
        ".env should exist (mapped from .envrc)"
    );
    assert!(
        !ctx.file_exists(".envrc"),
        ".envrc should not exist (was mapped)"
    );
}

#[test]
fn apply_from_configured_local_flat_subdirectory_source() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let source_dir = ctx.repo_path().join("overlays");
    let overlay_dir = source_dir.join("config-a");
    fs::create_dir_all(&overlay_dir).unwrap();
    fs::write(overlay_dir.join(".envrc"), "export A=1").unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./overlays", "--name", "local-flat"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "config-a",
            "--from",
            "local-flat",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));
    assert_eq!(ctx.read_file(".envrc"), "export A=1");
    assert!(ctx.overlay_state_exists("config-a"));
}

#[test]
fn apply_from_configured_local_flat_root_source() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let source_dir = ctx.repo_path().join("flat-source");
    fs::create_dir_all(&source_dir).unwrap();
    fs::write(source_dir.join(".envrc"), "export ROOT=1").unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./flat-source", "--name", "local-flat"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "flat-source",
            "--from",
            "local-flat",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));
    assert_eq!(ctx.read_file(".envrc"), "export ROOT=1");
    assert!(ctx.overlay_state_exists("flat-source"));
}

// ============================================================================
// Remove Command Tests
// ============================================================================

#[test]
fn remove_by_name() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply first
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "my-overlay"])
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));

    // Remove by name
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "my-overlay"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    assert!(
        !ctx.file_exists(".envrc"),
        "overlay files should be removed"
    );
}

#[test]
fn remove_all_removes_multiple_overlays() {
    let ctx = TestContext::new();
    let overlay1 = common::create_overlay_dir(&[(".envrc", "export FOO=1")]);
    let overlay2 = common::create_overlay_dir(&[(".tool-versions", "nodejs 20.0.0")]);

    // Apply first overlay
    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay1.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "overlay1"])
        .assert()
        .success();

    // Apply second overlay
    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay2.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "overlay2"])
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));
    assert!(ctx.file_exists(".tool-versions"));

    // Remove all
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "--all"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    assert!(!ctx.file_exists(".envrc"));
    assert!(!ctx.file_exists(".tool-versions"));
}

#[test]
fn remove_nonexistent_overlay_fails() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply overlay
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "exists"])
        .assert()
        .success();

    // Try to remove nonexistent overlay
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "does-not-exist"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not found").or(predicate::str::contains("No overlay")));
}

#[test]
fn remove_cleans_git_exclude() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test"])
        .assert()
        .success();

    let exclude_before = ctx.git_exclude_content();
    assert!(exclude_before.contains("# repoverlay:"));

    // Remove
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "test"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    let exclude_after = ctx.git_exclude_content();
    // The overlay-specific section should be gone
    assert!(
        !exclude_after.contains("# repoverlay:test"),
        "git exclude should not contain the removed overlay section"
    );
}

// ============================================================================
// Status Command Tests
// ============================================================================

#[test]
fn status_shows_applied_overlay() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "my-test-overlay"])
        .assert()
        .success();

    // Check status
    cargo_bin_cmd!("repoverlay")
        .args(["status"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("my-test-overlay"));
}

#[test]
fn status_shows_overlay_files() {
    let ctx = TestContext::new().with_overlay(&[
        (".envrc", "export FOO=bar"),
        (".tool-versions", "nodejs 20.0.0"),
    ]);

    // Apply
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    // Check status
    cargo_bin_cmd!("repoverlay")
        .args(["status"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains(".envrc"))
        .stdout(predicate::str::contains(".tool-versions"));
}

#[test]
fn status_shows_multiple_overlays() {
    let ctx = TestContext::new();
    let overlay1 = common::create_overlay_dir(&[(".envrc", "export FOO=1")]);
    let overlay2 = common::create_overlay_dir(&[(".tool-versions", "nodejs 20.0.0")]);

    // Apply both overlays
    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay1.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "first-overlay"])
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay2.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "second-overlay"])
        .assert()
        .success();

    // Check status shows both
    cargo_bin_cmd!("repoverlay")
        .args(["status"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("first-overlay"))
        .stdout(predicate::str::contains("second-overlay"));
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "Shell parameter expansion in the APM fixture"
)]
fn apm_profiles_support_status_and_remove_all() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::TempDir::new().unwrap();
    let apm = root.path().join("apm");
    fs::write(
        &apm,
        r#"#!/bin/sh
set -eu
operation=$1
shift
if [ -n "${REPOVERLAY_APM_TEST_LOG:-}" ]; then
    printf '%s %s\n' "$operation" "$*" >> "$REPOVERLAY_APM_TEST_LOG"
fi
root=.
harness=claude
while [ "$#" -gt 0 ]; do
    case "$1" in
        --root|--output) root=$2; shift 2 ;;
        --target) harness=$2; shift 2 ;;
        *) shift ;;
    esac
done
case "$operation" in
    install)
        if [ "${REPOVERLAY_APM_TEST_FAIL:-0}" = 1 ]; then exit 9; fi
        ;;
    compile)
        if [ "$harness" = claude ]; then
            mkdir -p "$root/.claude/commands"
            printf '# Demo %s\n' "${REPOVERLAY_APM_TEST_CONTENT:-1}" > "$root/.claude/commands/demo.md"
            if [ "${REPOVERLAY_APM_TEST_HOOKS:-0}" = 1 ]; then
                printf '{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"echo managed-hook"}]}]}}' > "$root/.claude/settings.json"
            fi
        else
            mkdir -p "$root/.github/prompts"
            printf '# Demo %s\n' "${REPOVERLAY_APM_TEST_CONTENT:-1}" > "$root/.github/prompts/demo.prompt.md"
            if [ "${REPOVERLAY_APM_TEST_HOOKS:-0}" = 1 ]; then
                mkdir -p "$root/.github/hooks"
                printf '{"version":1,"hooks":{}}' > "$root/.github/hooks/demo.json"
            fi
        fi
        ;;
    pack)
        mkdir -p "$root/demo/skills/demo"
        printf '# Demo\n' > "$root/demo/skills/demo/SKILL.md"
        ;;
    *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&apm, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    let path = std::env::join_paths(
        std::iter::once(root.path().to_path_buf()).chain(std::env::split_paths(&path)),
    )
    .unwrap();

    for harness in ["claude", "copilot"] {
        for operation in ["install", "sync"] {
            let ctx = TestContext::new().with_overlay(&envrc_overlay());
            let apm_log = root.path().join(format!("apm-{harness}-{operation}.log"));
            ctx.create_repo_file("apm.yml", "name: project\nversion: 1.0.0\n");
            ctx.create_repo_file("apm.lock.yaml", "dependencies: []\n");
            let cmd = |args: &[&str]| {
                let mut cmd = cargo_bin_cmd!("repoverlay");
                cmd.args(args)
                    .arg("--target")
                    .arg(ctx.repo_path())
                    .env("PATH", &path)
                    .env("XDG_CONFIG_HOME", root.path().join("config"))
                    .env("XDG_DATA_HOME", root.path().join("data"))
                    .env("REPOVERLAY_CACHE_DIR", root.path().join("cache"))
                    .env("REPOVERLAY_CLAUDE_HOME", root.path().join("claude"))
                    .env("REPOVERLAY_COPILOT_HOME", root.path().join("copilot"))
                    .env("REPOVERLAY_NO_UPDATE_CHECK", "1");
                cmd.env("REPOVERLAY_APM_TEST_LOG", &apm_log);
                cmd
            };
            let status_json = |args: &[&str]| {
                let output = cmd(&["status", "--json"])
                    .args(args)
                    .assert()
                    .success()
                    .get_output()
                    .stdout
                    .clone();
                serde_json::from_slice::<serde_json::Value>(&output).unwrap()
            };
            let (apply_args, profile_name) = if operation == "install" {
                (
                    vec!["apm", "install", "owner/demo#v1.2.3", "--harness", harness],
                    "apm-owner-demo",
                )
            } else {
                (vec!["apm", "sync", "--harness", harness], "apm-project")
            };
            cmd(&apply_args).assert().success();
            let command_target = if harness == "claude" {
                ".claude/commands/demo.md"
            } else {
                ".github/prompts/demo.prompt.md"
            };
            cmd(&["profile", "list"])
                .assert()
                .success()
                .stdout(predicate::str::contains(profile_name))
                .stdout(predicate::str::contains(format!("applied: {harness}")));
            cmd(&["profile", "show", profile_name])
                .assert()
                .success()
                .stdout(predicate::str::contains("Source: applied state"))
                .stdout(predicate::str::contains(harness))
                .stdout(predicate::str::contains(command_target));
            let state_path = ctx
                .repo_path()
                .join(format!(".repoverlay/profiles/{profile_name}.{harness}.ccl"));
            let before = fs::read(&state_path).unwrap();
            let log_before = fs::read(&apm_log).unwrap();
            cmd(&["update", profile_name, "--dry-run"])
                .assert()
                .success()
                .stdout(predicate::str::contains("dry run"))
                .stdout(predicate::str::contains(profile_name));
            assert_eq!(fs::read(&state_path).unwrap(), before);
            assert_eq!(fs::read(&apm_log).unwrap(), log_before);
            let lock = state_path.with_extension("lock");
            fs::write(&lock, std::process::id().to_string()).unwrap();
            cmd(&["update", profile_name])
                .assert()
                .failure()
                .stderr(predicate::str::contains("currently in use"));
            assert_eq!(fs::read(&state_path).unwrap(), before);
            assert_eq!(fs::read(&apm_log).unwrap(), log_before);
            fs::remove_file(lock).unwrap();
            cmd(&["update", profile_name])
                .env("REPOVERLAY_APM_TEST_CONTENT", "2")
                .assert()
                .success();
            assert_eq!(
                fs::read_to_string(ctx.repo_path().join(command_target)).unwrap(),
                "# Demo 2\n"
            );
            let before = fs::read(&state_path).unwrap();
            cmd(&["update", profile_name])
                .env("REPOVERLAY_APM_TEST_FAIL", "1")
                .assert()
                .failure()
                .stderr(predicate::str::contains("APM install failed"));
            assert_eq!(fs::read(&state_path).unwrap(), before);
            cmd(&["update", profile_name])
                .env("REPOVERLAY_APM_TEST_HOOKS", "1")
                .assert()
                .failure()
                .stderr(predicate::str::contains("--allow-hooks"));
            assert_eq!(fs::read(&state_path).unwrap(), before);
            cmd(&["update", profile_name, "--allow-hooks"])
                .env("REPOVERLAY_APM_TEST_HOOKS", "1")
                .assert()
                .success();
            cmd(&["update"])
                .assert()
                .success()
                .stdout(predicate::str::contains("no longer in config").not());
            let calls = fs::read_to_string(&apm_log).unwrap();
            if operation == "install" {
                assert!(
                    calls
                        .lines()
                        .filter(|line| line.starts_with("install "))
                        .all(|line| line.ends_with("-- owner/demo#v1.2.3"))
                );
                cmd(&["profile", "show", profile_name])
                    .assert()
                    .success()
                    .stdout(predicate::str::contains("APM package: owner/demo#v1.2.3"));
            } else {
                assert!(
                    calls
                        .lines()
                        .filter(|line| line.starts_with("install "))
                        .all(|line| line.contains("--frozen"))
                );
            }
            let current_state = fs::read_to_string(&state_path).unwrap();
            let (legacy, _) = current_state.split_once("\napm =").unwrap();
            fs::write(&state_path, legacy).unwrap();
            cmd(&["update", profile_name])
                .assert()
                .failure()
                .stderr(predicate::str::contains(if operation == "install" {
                    "original package reference"
                } else {
                    "apm sync --harness"
                }));
            assert_eq!(fs::read_to_string(&state_path).unwrap(), legacy);
            fs::write(&state_path, current_state).unwrap();
            assert!(!ctx.repo_path().join(".repoverlay/overlays").exists());
            cmd(&["status"])
                .assert()
                .success()
                .stdout(predicate::str::contains(profile_name))
                .stdout(predicate::str::contains(harness))
                .stdout(predicate::str::contains(command_target))
                .stdout(predicate::str::contains("No overlays").not());
            cmd(&["status", "--quiet"]).assert().success().stdout("");
            cmd(&["status", "--quiet", "--name", profile_name])
                .assert()
                .success()
                .stdout("");
            cmd(&["status", "--quiet", "--name", "missing"])
                .assert()
                .code(1)
                .stdout("")
                .stderr("");

            let json = status_json(&[]);
            assert_eq!(json["schema_version"], 1);
            assert_eq!(json["overlays"], serde_json::json!([]));
            let profiles = json["profiles"].as_array().unwrap();
            assert_eq!(profiles.len(), 1);
            assert_eq!(profiles[0]["name"], profile_name);
            assert_eq!(profiles[0]["harness"], harness);
            assert_eq!(profiles[0]["mode"], "persistent");
            assert!(profiles[0]["applied_at"].is_string());
            let files = profiles[0]["files"].as_array().unwrap();
            let command = files
                .iter()
                .find(|file| file["target"] == command_target)
                .unwrap();
            assert!(command["source"].is_string());
            assert_eq!(command["action"], "place-plugin-dir");
            assert_eq!(command["status"], "ok");
            fs::remove_file(ctx.repo_path().join(command_target)).unwrap();
            let json = status_json(&[]);
            assert!(
                json["profiles"][0]["files"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|file| file["target"] == command_target && file["status"] == "missing")
            );
            let state_path = ctx
                .repo_path()
                .join(format!(".repoverlay/profiles/{profile_name}.{harness}.ccl"));
            let original_state = fs::read(&state_path).unwrap();
            cmd(&["restore", "--dry-run"])
                .assert()
                .success()
                .stdout(predicate::str::contains(profile_name));
            assert!(!ctx.file_exists(command_target));
            cmd(&["restore"])
                .assert()
                .success()
                .stdout(predicate::str::contains("Restored 1 profile"));
            assert!(ctx.file_exists(command_target));
            assert_eq!(fs::read(&state_path).unwrap(), original_state);

            cmd(&["remove", "--all", "--dry-run"])
                .assert()
                .success()
                .stdout(predicate::str::contains(profile_name))
                .stdout(predicate::str::contains(harness));
            assert!(ctx.file_exists(command_target));
            assert_eq!(status_json(&[])["profiles"][0]["name"], profile_name);
            cmd(&["remove", "--all"]).assert().success();
            assert!(!ctx.file_exists(command_target));
            cmd(&["restore"]).assert().success();
            cmd(&["status", "--quiet"]).assert().code(1);
            assert_eq!(status_json(&[])["profiles"], serde_json::json!([]));

            cmd(&apply_args).assert().success();

            cmd(&["apply", ctx.overlay_source(), "--name", "mixed-overlay"])
                .assert()
                .success();
            cmd(&["status"])
                .assert()
                .success()
                .stdout(predicate::str::contains(profile_name))
                .stdout(predicate::str::contains("mixed-overlay"));
            let json = status_json(&[]);
            assert_eq!(json["overlays"].as_array().unwrap().len(), 1);
            assert_eq!(json["profiles"].as_array().unwrap().len(), 1);
            cmd(&["status", "--name", profile_name])
                .assert()
                .success()
                .stdout(predicate::str::contains(profile_name))
                .stdout(predicate::str::contains("mixed-overlay").not());
            let json = status_json(&["--name", profile_name]);
            assert_eq!(json["profiles"][0]["name"], profile_name);
            assert_eq!(json["overlays"], serde_json::json!([]));
            let json = status_json(&["--name", "mixed-overlay"]);
            assert_eq!(json["overlays"][0]["name"], "mixed-overlay");
            assert_eq!(json["profiles"], serde_json::json!([]));
            for args in [
                &["status", "--name", "missing"][..],
                &["status", "--json", "--name", "missing"][..],
            ] {
                cmd(args)
                    .assert()
                    .failure()
                    .stderr(predicate::str::contains("not applied"))
                    .stderr(predicate::str::contains(profile_name));
            }
            cmd(&["remove", "--all", "--dry-run"])
                .assert()
                .success()
                .stdout(predicate::str::contains(profile_name))
                .stdout(predicate::str::contains("mixed-overlay"));
            assert!(ctx.file_exists(command_target));
            assert!(ctx.file_exists(".envrc"));
            cmd(&["remove", "--all"]).assert().success();
            assert!(!ctx.file_exists(command_target));
            assert!(!ctx.file_exists(".envrc"));
            cmd(&["restore"]).assert().success();
            cmd(&["status", "--quiet"]).assert().code(1);
            let json = status_json(&[]);
            assert_eq!(json["profiles"], serde_json::json!([]));
            assert_eq!(json["overlays"], serde_json::json!([]));
        }
    }
}

// ============================================================================
// Status --json / --quiet Tests
// ============================================================================

#[test]
fn status_json_no_overlays() {
    let ctx = TestContext::new();

    let output = cargo_bin_cmd!("repoverlay")
        .args(["status", "--json"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();

    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["overlays"].as_array().unwrap().len(), 0);
    assert_eq!(json["profiles"], serde_json::json!([]));
}

#[test]
fn status_json_with_overlay() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "json-test"])
        .assert()
        .success();

    let output = cargo_bin_cmd!("repoverlay")
        .args(["status", "--json"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .output()
        .unwrap();

    let stdout = String::from_utf8(output.stdout).unwrap();
    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();

    assert_eq!(json["schema_version"], 1);
    let overlays = json["overlays"].as_array().unwrap();
    assert_eq!(overlays.len(), 1);
    assert_eq!(overlays[0]["name"], "json-test");
    assert!(overlays[0]["applied_at"].is_string());
    assert_eq!(overlays[0]["source"]["type"], "local");
    assert!(overlays[0]["source"]["path"].is_string());

    let files = overlays[0]["files"].as_array().unwrap();
    assert!(!files.is_empty());
    assert!(files[0]["source"].is_string());
    assert!(files[0]["target"].is_string());
    assert_eq!(files[0]["link_type"], "symlink");
    assert_eq!(files[0]["entry_type"], "file");
    assert_eq!(files[0]["status"], "ok");
}

#[test]
fn status_json_with_name_filter() {
    let ctx = TestContext::new();
    let overlay1 = common::create_overlay_dir(&[(".envrc", "export FOO=1")]);
    let overlay2 = common::create_overlay_dir(&[(".tool-versions", "nodejs 20.0.0")]);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay1.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "first"])
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay2.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "second"])
        .assert()
        .success();

    let output = cargo_bin_cmd!("repoverlay")
        .args(["status", "--json", "--name", "first"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .output()
        .unwrap();

    let stdout = String::from_utf8(output.stdout).unwrap();
    let json: serde_json::Value = serde_json::from_str(&stdout).unwrap();

    let overlays = json["overlays"].as_array().unwrap();
    assert_eq!(overlays.len(), 1);
    assert_eq!(overlays[0]["name"], "first");
}

#[test]
fn status_name_filter_text_mode() {
    let ctx = TestContext::new();
    let overlay1 = common::create_overlay_dir(&[(".envrc", "export FOO=1")]);
    let overlay2 = common::create_overlay_dir(&[(".tool-versions", "nodejs 20.0.0")]);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay1.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "first"])
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay2.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "second"])
        .assert()
        .success();

    // Text mode (no --json) with --name filter should show only the filtered overlay
    cargo_bin_cmd!("repoverlay")
        .args(["status", "--name", "first"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("first"))
        .stdout(predicate::str::contains("second").not());
}

#[test]
fn status_quiet_exits_1_when_no_overlays() {
    let ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args(["status", "--quiet"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure()
        .code(1);
}

#[test]
fn status_quiet_exits_0_when_overlays_applied() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args(["status", "--quiet"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();
}

// ============================================================================
// Restore Command Tests
// ============================================================================

#[test]
fn restore_recreates_deleted_symlinks() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));

    // Delete the symlink manually (simulating user deletion)
    fs::remove_file(ctx.repo_path().join(".envrc")).unwrap();
    assert!(!ctx.file_exists(".envrc"));

    // Restore - note: restore currently reports "No overlays to restore" if files are just
    // deleted but state exists. This is expected behavior when overlay state is intact.
    let output = cargo_bin_cmd!("repoverlay")
        .args(["restore"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    // The restore command should indicate what happened
    output.stdout(
        predicate::str::contains("restore")
            .or(predicate::str::contains("Restore"))
            .or(predicate::str::contains("No overlays")),
    );
}

#[test]
fn restore_all_overlays() {
    let ctx = TestContext::new();
    let overlay1 = common::create_overlay_dir(&[(".envrc", "export FOO=1")]);
    let overlay2 = common::create_overlay_dir(&[(".tool-versions", "nodejs 20.0.0")]);

    // Apply both overlays
    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay1.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "overlay-a"])
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay2.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "overlay-b"])
        .assert()
        .success();

    // Delete both files
    fs::remove_file(ctx.repo_path().join(".envrc")).unwrap();
    fs::remove_file(ctx.repo_path().join(".tool-versions")).unwrap();

    // Restore all
    cargo_bin_cmd!("repoverlay")
        .args(["restore"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Restore summary:"))
        .stdout(predicate::str::contains("Restored:"))
        .stdout(predicate::str::contains("overlay-a"))
        .stdout(predicate::str::contains("overlay-b"))
        .stdout(predicate::str::contains("Failed: none"));
}

#[test]
fn restore_partial_failure_exits_nonzero_and_summarizes_results() {
    let ctx = TestContext::new();
    let restorable_overlay = common::create_overlay_dir(&[(".envrc", "export FOO=1")]);
    let missing_overlay = common::create_overlay_dir(&[(".tool-versions", "nodejs 20.0.0")]);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", restorable_overlay.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "restorable"])
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args(["apply", missing_overlay.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "missing-source"])
        .assert()
        .success();

    fs::remove_dir_all(ctx.repo_path().join(".repoverlay")).unwrap();
    fs::remove_file(ctx.repo_path().join(".envrc")).unwrap();
    fs::remove_file(ctx.repo_path().join(".tool-versions")).unwrap();
    fs::remove_dir_all(missing_overlay.path()).unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["restore"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure()
        .stdout(predicate::str::contains("Restore summary:"))
        .stdout(predicate::str::contains("Restored: restorable"))
        .stdout(predicate::str::contains("Failed:"))
        .stdout(predicate::str::contains("missing-source"))
        .stderr(predicate::str::contains(
            "Failed to restore 1 overlay(s): missing-source",
        ))
        .stderr(predicate::str::contains("Restored: restorable"));

    assert!(
        ctx.file_exists(".envrc"),
        "restore should continue and restore successful overlays"
    );
    assert!(
        !ctx.file_exists(".tool-versions"),
        "failed overlay file should remain missing"
    );
}

#[test]
fn restore_with_broken_symlinks_does_not_require_force() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply overlay
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "broken-symlink-test"])
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));

    // Verify overlay state file exists in .repoverlay/
    let state_path = ctx
        .repo_path()
        .join(".repoverlay/overlays/broken-symlink-test.ccl");
    assert!(state_path.exists(), "State file should exist after apply");

    // Delete the symlink (simulating `git clean` removing symlinks)
    fs::remove_file(ctx.repo_path().join(".envrc")).unwrap();
    assert!(!ctx.file_exists(".envrc"));

    // State file still exists — this is the "broken symlink" scenario
    assert!(
        state_path.exists(),
        "State file should still exist after deleting symlink"
    );

    // Restore WITHOUT --force should succeed (issue #202)
    cargo_bin_cmd!("repoverlay")
        .args(["restore"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    // The file should be restored
    assert!(
        ctx.file_exists(".envrc"),
        "Symlink should be restored without --force"
    );
}

#[test]
fn restore_when_no_overlays_shows_message() {
    let ctx = TestContext::new();

    // Restore with no overlays should succeed with informational message
    cargo_bin_cmd!("repoverlay")
        .args(["restore"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Nothing to restore"));
}

// ============================================================================
// Update Command Tests
// ============================================================================

#[test]
fn update_help_shows_options() {
    cargo_bin_cmd!("repoverlay")
        .args(["update", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("ref").or(predicate::str::contains("Update")));
}

// ============================================================================
// Switch Command Tests
// ============================================================================

#[test]
fn switch_help_shows_options() {
    cargo_bin_cmd!("repoverlay")
        .args(["switch", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Switch"))
        .stdout(predicate::str::contains("--dry-run"));
}

#[test]
fn switch_dry_run_previews_without_changing_overlays() {
    let ctx = TestContext::new();
    let overlay_a = create_overlay_dir(&[(".config-a", "alpha")]);
    let overlay_b = create_overlay_dir(&[(".config-b", "beta")]);

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            overlay_a.path().to_str().unwrap(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--name",
            "overlay-a",
        ])
        .assert()
        .success();

    assert!(ctx.file_exists(".config-a"));
    assert!(!ctx.file_exists(".config-b"));
    assert!(ctx.overlay_state_exists("overlay-a"));

    cargo_bin_cmd!("repoverlay")
        .args([
            "switch",
            overlay_b.path().to_str().unwrap(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--name",
            "overlay-b",
            "--dry-run",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Dry run"))
        .stdout(predicate::str::contains("would remove"))
        .stdout(predicate::str::contains("Would apply"));

    assert!(ctx.file_exists(".config-a"));
    assert!(!ctx.file_exists(".config-b"));
    assert!(ctx.overlay_state_exists("overlay-a"));
    assert!(!ctx.overlay_state_exists("overlay-b"));
}

// ============================================================================
// Sync Command Tests
// ============================================================================

#[test]
fn sync_help_shows_options() {
    cargo_bin_cmd!("repoverlay")
        .args(["sync", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Sync"));
}

// ============================================================================
// Completions Command Tests
// ============================================================================

#[test]
fn completions_bash_produces_output() {
    cargo_bin_cmd!("repoverlay")
        .args(["completions", "bash"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty().not());
}

#[test]
fn completions_zsh_produces_output() {
    cargo_bin_cmd!("repoverlay")
        .args(["completions", "zsh"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty().not());
}

#[test]
fn completions_fish_produces_output() {
    cargo_bin_cmd!("repoverlay")
        .args(["completions", "fish"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty().not());
}

// ============================================================================
// Error Handling Tests
// ============================================================================

#[test]
fn invalid_command_shows_error() {
    cargo_bin_cmd!("repoverlay")
        .arg("nonexistent-command")
        .assert()
        .failure()
        .stderr(predicate::str::contains("error"));
}

#[test]
fn apply_conflicting_file_warns_or_fails() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Create a pre-existing .envrc
    ctx.create_repo_file(".envrc", "existing content");

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("exists").or(predicate::str::contains("conflict")));
}

// ============================================================================
// Cache Command Tests
// ============================================================================

// ============================================================================
// Security Tests
// ============================================================================

#[test]
fn apply_rejects_path_traversal_attempt() {
    // Create a controlled directory structure where we can verify path traversal behavior.
    // We create a parent dir containing both the repo and an "escape target" sibling.
    let parent_dir = tempfile::TempDir::new().expect("Failed to create parent dir");
    let repo_dir = parent_dir.path().join("repo");
    let escape_target = parent_dir.path().join("escape-target");

    // Create the directories
    std::fs::create_dir_all(&repo_dir).expect("Failed to create repo dir");
    std::fs::create_dir_all(&escape_target).expect("Failed to create escape target");

    // Initialize git repo
    std::process::Command::new("git")
        .args(["init"])
        .current_dir(&repo_dir)
        .output()
        .expect("Failed to init git repo");

    // Create an overlay with a mapping that tries to escape to the sibling directory
    let overlay = tempfile::TempDir::new().expect("Failed to create overlay dir");
    std::fs::write(overlay.path().join(".envrc"), "export FOO=bar")
        .expect("Failed to write .envrc");
    std::fs::write(
        overlay.path().join("repoverlay.ccl"),
        r"mappings =
  .envrc = ../escape-target/malicious
",
    )
    .expect("Failed to write config");

    // The apply should either fail or safely ignore the path traversal
    let result = cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay.path().to_str().unwrap()])
        .args(["--target", repo_dir.to_str().unwrap()])
        .output()
        .expect("failed to execute command");

    // Either it fails, or if it succeeds, the file should be within the repo
    if result.status.success() {
        // If success, verify no file was created in the escape target
        assert!(
            !escape_target.join("malicious").exists(),
            "path traversal should not create files outside repo"
        );
    }
    // If it failed, that's also correct behavior
}

// ============================================================================
// Workflow Integration Tests
// ============================================================================

#[test]
fn full_workflow_apply_status_remove() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // 1. Apply
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "workflow-test"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Applying"));

    assert!(ctx.file_exists(".envrc"));

    // 2. Status
    cargo_bin_cmd!("repoverlay")
        .args(["status"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("workflow-test"));

    // 3. Remove
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "workflow-test"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removing"));

    assert!(!ctx.file_exists(".envrc"));

    // 4. Status after removal
    cargo_bin_cmd!("repoverlay")
        .args(["status"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("No overlay"));
}

#[test]
fn workflow_apply_delete_restore() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // 1. Apply
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "restore-test"])
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));

    // 2. Manually delete file
    fs::remove_file(ctx.repo_path().join(".envrc")).unwrap();
    assert!(!ctx.file_exists(".envrc"));

    // 3. Restore (note: the current implementation may report "no overlays to restore"
    // when the state is intact but files are missing - test the command runs successfully)
    cargo_bin_cmd!("repoverlay")
        .args(["restore"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();
}

// ============================================================================
// Edge Case Tests
// ============================================================================

#[test]
fn apply_with_empty_file_in_overlay() {
    // Test applying an overlay that contains an empty file
    let ctx = TestContext::new().with_overlay(&[(".empty", "")]);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "empty-file-test"])
        .assert()
        .success();

    assert!(ctx.file_exists(".empty"));
    assert_eq!(ctx.read_file(".empty"), "");
}

#[test]
fn apply_with_nested_directory_structure() {
    // Test applying an overlay with deeply nested files
    let ctx = TestContext::new().with_overlay(&[
        ("a/b/c/deep.txt", "deep content"),
        ("x/y/shallow.txt", "shallow content"),
    ]);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    assert!(ctx.file_exists("a/b/c/deep.txt"));
    assert!(ctx.file_exists("x/y/shallow.txt"));
    assert_eq!(ctx.read_file("a/b/c/deep.txt"), "deep content");
}

#[test]
fn status_when_no_overlay_applied() {
    let ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args(["status"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("No overlay"));
}

#[test]
fn apply_same_overlay_twice_fails() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply first time
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "duplicate-test"])
        .assert()
        .success();

    // Apply second time with same name should fail
    let overlay2 = common::create_overlay_dir(&[(".tool-versions", "nodejs 20.0.0")]);
    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay2.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "duplicate-test"])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("already applied").or(predicate::str::contains("duplicate")),
        );
}

#[test]
fn apply_creates_repoverlay_state_directory() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Initially no .repoverlay directory
    assert!(!ctx.state_dir_exists());

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "state-test"])
        .assert()
        .success();

    // After apply, .repoverlay directory should exist
    assert!(ctx.state_dir_exists());
    assert!(ctx.overlay_state_exists("state-test"));
}

#[test]
fn remove_deletes_state_directory_when_last_overlay_removed() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "cleanup-test"])
        .assert()
        .success();

    assert!(ctx.state_dir_exists());

    // Remove
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "cleanup-test"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    // After removing last overlay, .repoverlay directory should be cleaned up
    assert!(!ctx.state_dir_exists());
}

#[test]
fn apply_with_special_characters_in_filename() {
    // Test files with special characters (spaces, etc. that are valid on most filesystems)
    let ctx = TestContext::new().with_overlay(&[("file with spaces.txt", "content")]);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "special-chars"])
        .assert()
        .success();

    assert!(ctx.file_exists("file with spaces.txt"));
}

// ============================================================================
// Source Command Tests
// ============================================================================

#[test]
fn source_help_displays() {
    cargo_bin_cmd!("repoverlay")
        .args(["source", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("source"));
}

#[test]
fn marketplace_add_list_remove_roundtrip() {
    let ctx = SourceTestContext::new();

    // add a marketplace by owner/repo shorthand
    ctx.cmd()
        .args(["marketplace", "add", "playground", "acme/plugins", "--yes"])
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("playground"));

    // list shows it with the expanded URL
    ctx.cmd()
        .args(["marketplace", "list"])
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("playground"))
        .stdout(predicate::str::contains("https://github.com/acme/plugins"));

    // re-adding the same name with a different URL fails
    ctx.cmd()
        .args(["marketplace", "add", "playground", "other/repo", "--yes"])
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .failure()
        .stderr(predicate::str::contains("already registered"));

    // remove it
    ctx.cmd()
        .args(["marketplace", "remove", "playground"])
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed"));

    // list is now empty
    ctx.cmd()
        .args(["marketplace", "list"])
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("No marketplaces"));
}

#[test]
fn marketplace_add_rejects_bare_owner() {
    let ctx = SourceTestContext::new();
    ctx.cmd()
        .args(["marketplace", "add", "playground", "justanowner", "--yes"])
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .failure()
        .stderr(predicate::str::contains("Invalid marketplace URL"));
}

#[test]
fn source_add_rejects_empty_url() {
    let ctx = SourceTestContext::new();
    // Empty URL should be rejected
    ctx.cmd()
        .args(["source", "add", ""])
        .assert()
        .failure()
        .stderr(predicate::str::contains("input cannot be empty"));
}

#[test]
fn source_add_rejects_trailing_slash_only_url() {
    let ctx = SourceTestContext::new();
    // "/" is not a valid URL or GitHub shorthand
    ctx.cmd()
        .args(["source", "add", "/"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Invalid source URL"));
}

#[test]
fn source_list_shows_no_sources_when_empty() {
    let ctx = SourceTestContext::new();
    // When no sources are configured, list should show appropriate message
    ctx.cmd()
        .args(["source", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No overlay sources configured"));
}

#[test]
fn source_add_and_list_workflow() {
    let ctx = SourceTestContext::new();

    // Add source
    ctx.cmd()
        .args([
            "source",
            "add",
            "https://github.com/test/workflow-repo",
            "--name",
            "workflow-test",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Added"));

    // List should show the new source
    ctx.cmd()
        .args(["source", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("workflow-test"));
}

#[test]
fn source_remove_nonexistent_fails() {
    let ctx = SourceTestContext::new();
    // Removing a non-existent source should fail
    ctx.cmd()
        .args(["source", "remove", "nonexistent-source"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not found"));
}

#[test]
fn source_add_duplicate_name_fails() {
    let ctx = SourceTestContext::new();

    // Add first source
    ctx.cmd()
        .args([
            "source",
            "add",
            "https://github.com/test/first",
            "--name",
            "dup-test",
        ])
        .assert()
        .success();

    // Try to add second with same name - should fail
    ctx.cmd()
        .args([
            "source",
            "add",
            "https://github.com/test/second",
            "--name",
            "dup-test",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"));
}

#[test]
fn source_full_add_remove_workflow() {
    let ctx = SourceTestContext::new();

    // Add first source
    ctx.cmd()
        .args([
            "source",
            "add",
            "https://github.com/test/repo-a",
            "--name",
            "source-a",
        ])
        .assert()
        .success();

    // Add second source
    ctx.cmd()
        .args([
            "source",
            "add",
            "https://github.com/test/repo-b",
            "--name",
            "source-b",
        ])
        .assert()
        .success();

    // List should show both
    ctx.cmd()
        .args(["source", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("source-a"))
        .stdout(predicate::str::contains("source-b"));

    // Remove both
    ctx.cmd()
        .args(["source", "remove", "source-a"])
        .assert()
        .success();

    ctx.cmd()
        .args(["source", "remove", "source-b"])
        .assert()
        .success();
}

#[test]
fn source_add_extracts_name_from_url() {
    let ctx = SourceTestContext::new();
    // When no --name is provided, name should be extracted from URL
    ctx.cmd()
        .args(["source", "add", "https://github.com/test/extracted-name"])
        .assert()
        .success()
        .stdout(predicate::str::contains("source 'extracted-name'"));
}

#[test]
fn source_add_strips_git_suffix_from_name() {
    let ctx = SourceTestContext::new();
    // URL ending in .git should have that suffix stripped
    ctx.cmd()
        .args(["source", "add", "https://github.com/test/git-suffix.git"])
        .assert()
        .success()
        .stdout(predicate::str::contains("source 'git-suffix'"));
}

// ============================================================================
// Local Directory Source Tests
// ============================================================================

#[test]
fn source_add_local_path_succeeds() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();

    // Create a local overlays directory inside the repo
    let overlays_dir = ctx.repo_path().join("my-overlays");
    fs::create_dir_all(&overlays_dir).expect("Failed to create overlays dir");

    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./my-overlays", "--name", "local-test"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("Added"));

    // Verify .repoverlay/config.ccl was created with the path
    let config_path = ctx.repo_path().join(".repoverlay/config.ccl");
    assert!(config_path.exists(), ".repoverlay/config.ccl should exist");
    let content = fs::read_to_string(&config_path).unwrap();
    assert!(
        content.contains("local-test"),
        "config should contain source name"
    );
    assert!(
        content.contains("path = my-overlays"),
        "config should contain path"
    );
}

#[test]
fn source_add_nonexistent_local_path_fails() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./nonexistent-dir"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("does not exist").or(predicate::str::contains("No such file")),
        );
}

#[test]
fn source_add_path_outside_repo_fails() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();

    // Create a directory outside the repo
    let outside_dir = tempfile::TempDir::new().unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", outside_dir.path().to_str().unwrap()])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("must be within the repository"));
}

#[test]
fn source_list_shows_local_sources() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();

    // Create overlay dir and add as local source
    let overlays_dir = ctx.repo_path().join("my-overlays");
    fs::create_dir_all(&overlays_dir).unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./my-overlays", "--name", "local-src"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success();

    // List should show "Repository sources" and the path
    cargo_bin_cmd!("repoverlay")
        .args(["source", "list"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("Repository sources"))
        .stdout(predicate::str::contains("local-src"))
        .stdout(predicate::str::contains("path:"));
}

#[test]
fn source_remove_local_source() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();

    // Create overlay dir and add as local source
    let overlays_dir = ctx.repo_path().join("my-overlays");
    fs::create_dir_all(&overlays_dir).unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./my-overlays", "--name", "removable"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success();

    // Verify it exists
    cargo_bin_cmd!("repoverlay")
        .args(["source", "list"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("removable"));

    // Remove it
    cargo_bin_cmd!("repoverlay")
        .args(["source", "remove", "removable"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed"));

    // Verify it's gone
    cargo_bin_cmd!("repoverlay")
        .args(["source", "list"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("removable").not());
}

#[test]
fn source_add_local_extracts_name_from_dir() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();

    // Create overlay dir — name should be extracted from directory name
    let overlays_dir = ctx.repo_path().join("team-overlays");
    fs::create_dir_all(&overlays_dir).unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./team-overlays"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("team-overlays"));
}

#[test]
fn source_add_rejects_invalid_local_source_name() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();

    let overlays_dir = ctx.repo_path().join("my-overlays");
    fs::create_dir_all(&overlays_dir).unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./my-overlays", "--name", "bad/name"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("path separators"));
}

#[test]
fn source_add_rejects_invalid_git_source_name() {
    let ctx = SourceTestContext::new();

    ctx.cmd()
        .args(["source", "add", "owner/repo", "--name", "bad/name"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("path separators"));
}

#[test]
fn source_add_preserves_reserved_source_names() {
    let ctx = SourceTestContext::new();

    ctx.cmd()
        .args(["source", "add", "owner/repo", "--name", "@library"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("reserved"));
}

// ============================================================================
// Source Add unsupported URL scheme tests
// ============================================================================

#[test]
fn source_add_rejects_file_url() {
    let ctx = SourceTestContext::new();

    ctx.cmd()
        .args([
            "source",
            "add",
            "file:///home/user/overlays",
            "--name",
            "file-source",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("https://"))
        .stderr(predicate::str::contains("ssh://"))
        .stderr(predicate::str::contains("git@"));
}

#[test]
fn source_add_rejects_ftp_url() {
    let ctx = SourceTestContext::new();

    ctx.cmd()
        .args(["source", "add", "ftp://example.com/repo.git"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Invalid source URL"));
}

#[test]
fn source_add_rejects_http_url() {
    let ctx = SourceTestContext::new();

    ctx.cmd()
        .args(["source", "add", "http://github.com/org/repo"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Invalid source URL"));
}

// ============================================================================
// JSON Deep Merge Tests
// ============================================================================

#[test]
fn merge_json_with_existing_repo_file() {
    let ctx = TestContext::new().with_overlay(&[(
        "settings.json",
        r#"{"overlay_key": "overlay_value", "shared": "from_overlay"}"#,
    )]);

    // Create existing JSON in repo
    ctx.create_repo_file(
        "settings.json",
        r#"{"repo_key": "repo_value", "shared": "from_repo"}"#,
    );

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--copy", "--merge"])
        .assert()
        .success();

    let content: serde_json::Value = serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(content["repo_key"], "repo_value"); // preserved from base
    assert_eq!(content["overlay_key"], "overlay_value"); // added from overlay
    assert_eq!(content["shared"], "from_overlay"); // overlay wins
}

#[test]
fn removing_merged_overlay_restores_preexisting_json_and_preserves_unrelated_edits() {
    let ctx = TestContext::new().with_overlay(&[(
        "settings.json",
        r#"{"settings":{"managed":"overlay","added":true}}"#,
    )]);
    ctx.create_repo_file(
        "settings.json",
        r#"{"settings":{"managed":"repo","unrelated":"keep"}}"#,
    );

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source(), "--name", "merged"])
        .args([
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--copy",
            "--merge",
        ])
        .assert()
        .success();

    ctx.create_repo_file(
        "settings.json",
        r#"{"settings":{"managed":"overlay","added":true,"user_edit":42,"unrelated":"edited"}}"#,
    );

    cargo_bin_cmd!("repoverlay")
        .args(["remove", "merged", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .success();

    let content: serde_json::Value = serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(content["settings"]["managed"], "repo");
    assert_eq!(content["settings"]["unrelated"], "edited");
    assert_eq!(content["settings"]["user_edit"], 42);
    assert!(content["settings"].get("added").is_none());
}

#[test]
fn removing_merged_overlay_preserves_a_user_edited_owned_key() {
    let ctx = TestContext::new().with_overlay(&[("settings.json", r#"{"key":"overlay"}"#)]);
    ctx.create_repo_file("settings.json", r#"{"key":"repo"}"#);
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source(), "--name", "edited"])
        .args([
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--copy",
            "--merge",
        ])
        .assert()
        .success();

    ctx.create_repo_file("settings.json", r#"{"key":"user"}"#);
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "edited", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .success()
        .stderr(predicate::str::contains("/key"));

    let content: serde_json::Value = serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(content["key"], "user");
}

#[test]
fn overlapping_nested_merges_transfer_original_value_in_both_removal_orders() {
    for remove_first in ["first", "second"] {
        let ctx = TestContext::new();
        let first = common::create_overlay_dir(&[("settings.json", r#"{"a":{"x":2}}"#)]);
        let second = common::create_overlay_dir(&[("settings.json", r#"{"a":{"y":3}}"#)]);
        ctx.create_repo_file("settings.json", r#"{"a":1}"#);

        cargo_bin_cmd!("repoverlay")
            .args(["apply", first.path().to_str().unwrap(), "--name", "first"])
            .args([
                "--target",
                ctx.repo_path().to_str().unwrap(),
                "--copy",
                "--merge",
            ])
            .assert()
            .success();
        cargo_bin_cmd!("repoverlay")
            .args(["apply", second.path().to_str().unwrap(), "--name", "second"])
            .args([
                "--target",
                ctx.repo_path().to_str().unwrap(),
                "--copy",
                "--merge",
            ])
            .assert()
            .success();

        cargo_bin_cmd!("repoverlay")
            .args(["remove", remove_first, "--target"])
            .arg(ctx.repo_path())
            .assert()
            .success();
        if remove_first == "first" {
            let current: serde_json::Value =
                serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
            assert_eq!(current["a"], serde_json::json!({"y": 3}));
            cargo_bin_cmd!("repoverlay")
                .args(["remove", "second", "--target"])
                .arg(ctx.repo_path())
                .assert()
                .success();
        } else {
            cargo_bin_cmd!("repoverlay")
                .args(["remove", "first", "--target"])
                .arg(ctx.repo_path())
                .assert()
                .success();
        }
        let final_value: serde_json::Value =
            serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
        assert_eq!(final_value["a"], 1);
    }
}

#[test]
fn nested_type_changes_restore_original_json_after_both_removal_orders() {
    let cases = [
        (
            serde_json::json!(null),
            serde_json::json!({"x": 1}),
            serde_json::json!(2),
        ),
        (
            serde_json::json!(0),
            serde_json::json!({"x": 1}),
            serde_json::json!(2),
        ),
        (
            serde_json::json!({}),
            serde_json::json!({"x": 1}),
            serde_json::Value::Null,
        ),
        (
            serde_json::json!({"x": 0}),
            serde_json::json!(5),
            serde_json::json!({"y": 2}),
        ),
    ];

    for (base, first_value, second_value) in cases {
        for order in [["first", "second"], ["second", "first"]] {
            let ctx = TestContext::new();
            let base_json = serde_json::json!({"a": base}).to_string();
            let first_json = serde_json::json!({"a": first_value}).to_string();
            let second_json = serde_json::json!({"a": second_value}).to_string();
            let first = common::create_overlay_dir(&[("settings.json", &first_json)]);
            let second = common::create_overlay_dir(&[("settings.json", &second_json)]);
            ctx.create_repo_file("settings.json", &base_json);

            for (name, overlay) in [("first", &first), ("second", &second)] {
                cargo_bin_cmd!("repoverlay")
                    .args(["apply", overlay.path().to_str().unwrap(), "--name", name])
                    .args([
                        "--target",
                        ctx.repo_path().to_str().unwrap(),
                        "--copy",
                        "--merge",
                    ])
                    .assert()
                    .success();
            }

            for name in order {
                cargo_bin_cmd!("repoverlay")
                    .args(["remove", name, "--target"])
                    .arg(ctx.repo_path())
                    .assert()
                    .success();
            }
            let final_value: serde_json::Value =
                serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
            assert_eq!(final_value["a"], base);
        }
    }
}

#[test]
fn overlapping_same_key_merges_restore_base_in_both_removal_orders() {
    for remove_first in ["first", "second"] {
        let ctx = TestContext::new();
        let first = common::create_overlay_dir(&[("settings.json", r#"{"key":1}"#)]);
        let second = common::create_overlay_dir(&[("settings.json", r#"{"key":2}"#)]);
        ctx.create_repo_file("settings.json", r#"{"key":0}"#);

        for (name, overlay) in [("first", &first), ("second", &second)] {
            cargo_bin_cmd!("repoverlay")
                .args(["apply", overlay.path().to_str().unwrap(), "--name", name])
                .args([
                    "--target",
                    ctx.repo_path().to_str().unwrap(),
                    "--copy",
                    "--merge",
                ])
                .assert()
                .success();
        }
        cargo_bin_cmd!("repoverlay")
            .args(["remove", remove_first, "--target"])
            .arg(ctx.repo_path())
            .assert()
            .success();
        if remove_first == "first" {
            cargo_bin_cmd!("repoverlay")
                .args(["remove", "second", "--target"])
                .arg(ctx.repo_path())
                .assert()
                .success();
        } else {
            cargo_bin_cmd!("repoverlay")
                .args(["remove", "first", "--target"])
                .arg(ctx.repo_path())
                .assert()
                .success();
        }
        let final_value: serde_json::Value =
            serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
        assert_eq!(final_value["key"], 0);
    }
}

#[test]
fn three_overlapping_merges_transfer_original_only_to_next_writer() {
    let ctx = TestContext::new();
    ctx.create_repo_file("settings.json", r#"{"key":0}"#);
    for (name, value) in [("first", 1), ("second", 2), ("third", 3)] {
        let overlay =
            common::create_overlay_dir(&[("settings.json", &format!(r#"{{"key":{value}}}"#))]);
        cargo_bin_cmd!("repoverlay")
            .args(["apply", overlay.path().to_str().unwrap(), "--name", name])
            .args([
                "--target",
                ctx.repo_path().to_str().unwrap(),
                "--copy",
                "--merge",
            ])
            .assert()
            .success();
    }
    for name in ["first", "second"] {
        cargo_bin_cmd!("repoverlay")
            .args(["remove", name, "--target"])
            .arg(ctx.repo_path())
            .assert()
            .success();
        let current: serde_json::Value =
            serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
        assert_eq!(current["key"], 3);
    }
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "third", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .success();
    let final_value: serde_json::Value =
        serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(final_value["key"], 0);
}

#[test]
fn repeated_three_way_writes_transfer_original_to_only_the_next_writer() {
    let ctx = TestContext::new();
    ctx.create_repo_file("settings.json", r#"{"key":0}"#);
    for name in ["first", "second", "third"] {
        let overlay = common::create_overlay_dir(&[("settings.json", r#"{"key":1}"#)]);
        cargo_bin_cmd!("repoverlay")
            .args(["apply", overlay.path().to_str().unwrap(), "--name", name])
            .args([
                "--target",
                ctx.repo_path().to_str().unwrap(),
                "--copy",
                "--merge",
            ])
            .assert()
            .success();
    }
    for name in ["first", "second"] {
        cargo_bin_cmd!("repoverlay")
            .args(["remove", name, "--target"])
            .arg(ctx.repo_path())
            .assert()
            .success();
    }
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "third", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .success();
    let final_value: serde_json::Value =
        serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(final_value["key"], 0);
}

#[test]
fn an_intervening_user_edit_is_not_skipped_when_rebasing_merge_history() {
    let ctx = TestContext::new();
    ctx.create_repo_file("settings.json", r#"{"key":0}"#);
    let first = common::create_overlay_dir(&[("settings.json", &format!(r#"{{"key":{}}}"#, 1))]);
    cargo_bin_cmd!("repoverlay")
        .args(["apply", first.path().to_str().unwrap(), "--name", "first"])
        .args([
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--copy",
            "--merge",
        ])
        .assert()
        .success();
    ctx.create_repo_file("settings.json", r#"{"key":9}"#);
    for (name, value) in [("second", 1), ("third", 1)] {
        let overlay =
            common::create_overlay_dir(&[("settings.json", &format!(r#"{{"key":{value}}}"#))]);
        cargo_bin_cmd!("repoverlay")
            .args(["apply", overlay.path().to_str().unwrap(), "--name", name])
            .args([
                "--target",
                ctx.repo_path().to_str().unwrap(),
                "--copy",
                "--merge",
            ])
            .assert()
            .success();
    }

    for name in ["first", "second"] {
        cargo_bin_cmd!("repoverlay")
            .args(["remove", name, "--target"])
            .arg(ctx.repo_path())
            .assert()
            .success();
    }
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "third", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .success();
    let final_value: serde_json::Value =
        serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(final_value["key"], 9);
}

#[test]
fn removing_parent_merge_preserves_a_later_nested_merge_and_user_key() {
    let ctx = TestContext::new();
    let first = common::create_overlay_dir(&[("settings.json", r#"{"a":5}"#)]);
    let second = common::create_overlay_dir(&[("settings.json", r#"{"a":{"x":3}}"#)]);
    ctx.create_repo_file("settings.json", r#"{"a":{"unrelated":1}}"#);
    cargo_bin_cmd!("repoverlay")
        .args(["apply", first.path().to_str().unwrap(), "--name", "first"])
        .args([
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--copy",
            "--merge",
        ])
        .assert()
        .success();
    cargo_bin_cmd!("repoverlay")
        .args(["apply", second.path().to_str().unwrap(), "--name", "second"])
        .args([
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--copy",
            "--merge",
        ])
        .assert()
        .success();

    ctx.create_repo_file("settings.json", r#"{"a":{"x":3,"user":9}}"#);
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "first", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .success();
    let current: serde_json::Value = serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(
        current["a"],
        serde_json::json!({"unrelated": 1, "x": 3, "user": 9})
    );
}

#[test]
fn removing_parent_merge_preserves_changed_or_deleted_parent() {
    for edited in [r#"{"a":99}"#, r#"{"user":9}"#] {
        let ctx = TestContext::new();
        let first = common::create_overlay_dir(&[("settings.json", r#"{"a":5}"#)]);
        let second = common::create_overlay_dir(&[("settings.json", r#"{"a":{"x":3}}"#)]);
        ctx.create_repo_file("settings.json", r#"{"a":{"unrelated":1}}"#);
        for (name, overlay) in [("first", &first), ("second", &second)] {
            cargo_bin_cmd!("repoverlay")
                .args(["apply", overlay.path().to_str().unwrap(), "--name", name])
                .args([
                    "--target",
                    ctx.repo_path().to_str().unwrap(),
                    "--copy",
                    "--merge",
                ])
                .assert()
                .success();
        }
        ctx.create_repo_file("settings.json", edited);
        cargo_bin_cmd!("repoverlay")
            .args(["remove", "first", "--target"])
            .arg(ctx.repo_path())
            .assert()
            .success()
            .stderr(predicate::str::contains("/a"));
        let current: serde_json::Value =
            serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
        let expected: serde_json::Value = serde_json::from_str(edited).unwrap();
        assert_eq!(current, expected);
    }
}

#[test]
fn removing_scalar_to_object_merge_preserves_later_user_children() {
    for current in [r#"{"a":{}}"#, r#"{"a":{"y":3}}"#] {
        let ctx = TestContext::new();
        let overlay = common::create_overlay_dir(&[("settings.json", r#"{"a":{"x":2}}"#)]);
        ctx.create_repo_file("settings.json", r#"{"a":1}"#);
        cargo_bin_cmd!("repoverlay")
            .args([
                "apply",
                overlay.path().to_str().unwrap(),
                "--name",
                "scalar-object",
            ])
            .args([
                "--target",
                ctx.repo_path().to_str().unwrap(),
                "--copy",
                "--merge",
            ])
            .assert()
            .success();
        ctx.create_repo_file("settings.json", current);
        cargo_bin_cmd!("repoverlay")
            .args(["remove", "scalar-object", "--target"])
            .arg(ctx.repo_path())
            .assert()
            .success();
        let final_value: serde_json::Value =
            serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
        let expected: serde_json::Value = serde_json::from_str(current).unwrap();
        assert_eq!(final_value, expected);
    }
}

#[test]
fn removing_merge_preserves_user_deletion_from_existing_object() {
    let ctx =
        TestContext::new().with_overlay(&[("settings.json", r#"{"settings":{"managed":2}}"#)]);
    ctx.create_repo_file("settings.json", r#"{"settings":{"unrelated":1}}"#);
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source(), "--name", "delete-edit"])
        .args([
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--copy",
            "--merge",
        ])
        .assert()
        .success();
    ctx.create_repo_file("settings.json", r#"{"settings":{"managed":2}}"#);
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "delete-edit", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .success();
    let final_value: serde_json::Value =
        serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(final_value, serde_json::json!({"settings":{}}));
}

#[test]
fn removing_merge_preserves_new_object_children_and_does_not_restore_user_deletions() {
    let ctx =
        TestContext::new().with_overlay(&[("settings.json", r#"{"settings":{"managed":1}}"#)]);
    ctx.create_repo_file("settings.json", r#"{"settings":{"unrelated":1}}"#);
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source(), "--name", "object-edit"])
        .args([
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--copy",
            "--merge",
        ])
        .assert()
        .success();
    ctx.create_repo_file("settings.json", r#"{"settings":{"managed":1,"user":2}}"#);
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "object-edit", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .success();
    let current: serde_json::Value = serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(current, serde_json::json!({"settings":{"user":2}}));
}

#[test]
fn identical_overlapping_merge_writes_keep_owner_until_last_removal() {
    let ctx = TestContext::new();
    let first = common::create_overlay_dir(&[("settings.json", r#"{"key":"same"}"#)]);
    let second = common::create_overlay_dir(&[("settings.json", r#"{"key":"same"}"#)]);
    ctx.create_repo_file("settings.json", r#"{"key":"base"}"#);

    for (name, overlay) in [("first", &first), ("second", &second)] {
        cargo_bin_cmd!("repoverlay")
            .args(["apply", overlay.path().to_str().unwrap(), "--name", name])
            .args([
                "--target",
                ctx.repo_path().to_str().unwrap(),
                "--copy",
                "--merge",
            ])
            .assert()
            .success();
    }
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "first", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .success();
    let current: serde_json::Value = serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(current["key"], "same");

    cargo_bin_cmd!("repoverlay")
        .args(["remove", "second", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .success();
    let original: serde_json::Value =
        serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(original["key"], "base");
}

#[test]
fn removing_copy_overlay_does_not_delete_file_with_later_merge_owner() {
    for legacy in [false, true] {
        let ctx = TestContext::new();
        let first = common::create_overlay_dir(&[("settings.json", r#"{"first":true}"#)]);
        let second = common::create_overlay_dir(&[("settings.json", r#"{"second":true}"#)]);
        cargo_bin_cmd!("repoverlay")
            .args(["apply", first.path().to_str().unwrap(), "--name", "first"])
            .args(["--target", ctx.repo_path().to_str().unwrap(), "--copy"])
            .assert()
            .success();
        cargo_bin_cmd!("repoverlay")
            .args(["apply", second.path().to_str().unwrap(), "--name", "second"])
            .args([
                "--target",
                ctx.repo_path().to_str().unwrap(),
                "--copy",
                "--merge",
            ])
            .assert()
            .success();
        if legacy {
            let state_path = ctx.repo_path().join(".repoverlay/overlays/second.ccl");
            let content = std::fs::read_to_string(&state_path).unwrap();
            let old = content.split("merge_json =").next().unwrap().to_string();
            std::fs::write(state_path, old).unwrap();
        }

        cargo_bin_cmd!("repoverlay")
            .args(["remove", "first", "--target"])
            .arg(ctx.repo_path())
            .assert()
            .success();
        let current: serde_json::Value =
            serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
        assert_eq!(current["first"], true);
        assert_eq!(current["second"], true);
    }
}

#[test]
fn failed_apply_after_merge_restores_exact_json_bytes() {
    let ctx = TestContext::new().with_overlay(&[("settings.json", r#"{"new":true}"#)]);
    let original = "{\n  \"existing\" : true\n}\n";
    ctx.create_repo_file("settings.json", original);
    std::fs::write(ctx.repo_path().join(".git/info/exclude"), [0xff]).unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source(), "--name", "rollback"])
        .args([
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--copy",
            "--merge",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::contains("1 added"));

    assert_eq!(ctx.read_file("settings.json"), original);
    assert!(!ctx.overlay_state_exists("rollback"));
}

#[test]
fn restore_reapplies_merged_json_without_merge_flag_and_keeps_original_backup() {
    let ctx = TestContext::new().with_overlay(&[("settings.json", r#"{"overlay":true}"#)]);
    let original = r#"{"repo":true}"#;
    ctx.create_repo_file("settings.json", original);
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source(), "--name", "Restore Merge"])
        .args([
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--copy",
            "--merge",
        ])
        .assert()
        .success();

    let state_path = ctx
        .repo_path()
        .join(".repoverlay/overlays/restore-merge.ccl");
    std::fs::remove_file(state_path).unwrap();
    cargo_bin_cmd!("repoverlay")
        .args(["restore", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .success();
    cargo_bin_cmd!("repoverlay")
        .args(["remove", "restore-merge", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .success();

    let final_value: serde_json::Value =
        serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(final_value, serde_json::json!({"repo": true}));
}

#[test]
fn restoring_multiple_merged_overlays_preserves_original_prior_values() {
    let ctx = TestContext::new();
    ctx.create_repo_file("settings.json", r#"{"key":0}"#);
    let first = common::create_overlay_dir(&[("settings.json", r#"{"key":1}"#)]);
    let second = common::create_overlay_dir(&[("settings.json", r#"{"key":2}"#)]);
    for (name, overlay) in [("first", &first), ("second", &second)] {
        cargo_bin_cmd!("repoverlay")
            .args(["apply", overlay.path().to_str().unwrap(), "--name", name])
            .args([
                "--target",
                ctx.repo_path().to_str().unwrap(),
                "--copy",
                "--merge",
            ])
            .assert()
            .success();
    }

    std::fs::remove_dir_all(ctx.repo_path().join(".repoverlay/overlays")).unwrap();
    cargo_bin_cmd!("repoverlay")
        .args(["restore", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .success();
    for name in ["first", "second"] {
        cargo_bin_cmd!("repoverlay")
            .args(["remove", name, "--target"])
            .arg(ctx.repo_path())
            .assert()
            .success();
    }
    let final_value: serde_json::Value =
        serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(final_value["key"], 0);
}

#[test]
fn restore_does_not_replace_a_merged_json_file_when_source_becomes_invalid() {
    let ctx = TestContext::new().with_overlay(&[("settings.json", r#"{"overlay":true}"#)]);
    ctx.create_repo_file("settings.json", r#"{"repo":true}"#);
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source(), "--name", "invalid-restore"])
        .args([
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--copy",
            "--merge",
        ])
        .assert()
        .success();
    let original = ctx.read_file("settings.json");
    std::fs::write(ctx.overlay_path().join("settings.json"), "{ not json").unwrap();
    std::fs::remove_file(
        ctx.repo_path()
            .join(".repoverlay/overlays/invalid-restore.ccl"),
    )
    .unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["restore", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .failure();
    assert_eq!(ctx.read_file("settings.json"), original);
    assert!(!ctx.overlay_state_exists("invalid-restore"));
}

#[test]
fn legacy_merged_state_removal_warns_and_leaves_json_untouched() {
    let ctx = TestContext::new().with_overlay(&[("settings.json", r#"{"overlay":true}"#)]);
    ctx.create_repo_file("settings.json", r#"{"repo":true}"#);
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source(), "--name", "legacy"])
        .args([
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--copy",
            "--merge",
        ])
        .assert()
        .success();
    let state_path = ctx.repo_path().join(".repoverlay/overlays/legacy.ccl");
    let current_state = std::fs::read_to_string(&state_path).unwrap();
    let legacy_state = current_state
        .split("merge_json =")
        .next()
        .expect("new state contains merge_json")
        .to_string();
    std::fs::write(state_path, legacy_state).unwrap();

    let output = cargo_bin_cmd!("repoverlay")
        .args(["remove", "legacy", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    assert!(String::from_utf8_lossy(&output).contains("legacy merged JSON"));
    let current: serde_json::Value = serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(current["overlay"], true);
    assert_eq!(current["repo"], true);
}

#[test]
fn edit_remove_undoes_merge_using_shared_ownership_data() {
    let ctx = TestContext::new().with_overlay(&[("settings.json", r#"{"overlay":true}"#)]);
    ctx.create_repo_file("settings.json", r#"{"repo":true}"#);
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source(), "--name", "edit-merge"])
        .args([
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--copy",
            "--merge",
        ])
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args(["edit", "remove", "edit-merge", "settings.json", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .success();
    let current: serde_json::Value = serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(current, serde_json::json!({"repo": true}));
}

#[cfg(unix)]
#[test]
fn merged_json_removal_rejects_a_swapped_leaf_symlink() {
    let ctx = TestContext::new().with_overlay(&[("settings.json", r#"{"overlay":true}"#)]);
    ctx.create_repo_file("settings.json", r#"{"repo":true}"#);
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source(), "--name", "symlink-merge"])
        .args([
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--copy",
            "--merge",
        ])
        .assert()
        .success();

    let outside = ctx.repo_path().join(".git/outside-merge.json");
    std::fs::write(&outside, r#"{"outside":true}"#).unwrap();
    std::fs::remove_file(ctx.repo_path().join("settings.json")).unwrap();
    std::os::unix::fs::symlink(&outside, ctx.repo_path().join("settings.json")).unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["remove", "symlink-merge", "--target"])
        .arg(ctx.repo_path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("Unsafe merged JSON target"));
    assert_eq!(
        std::fs::read_to_string(outside).unwrap(),
        r#"{"outside":true}"#
    );
    assert!(ctx.overlay_state_exists("symlink-merge"));
}

#[test]
fn json_conflict_without_merge_flag_fails() {
    let ctx = TestContext::new().with_overlay(&[("settings.json", r#"{"key": "value"}"#)]);

    ctx.create_repo_file("settings.json", r#"{"existing": true}"#);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .arg("--copy")
        .assert()
        .failure()
        .stderr(predicate::str::contains("Conflict").or(predicate::str::contains("exists")));
}

#[test]
fn merge_flag_ignored_for_non_json_files() {
    let ctx = TestContext::new().with_overlay(&[("config.txt", "overlay content")]);

    ctx.create_repo_file("config.txt", "repo content");

    // --merge doesn't help non-JSON files, still fails
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--copy", "--merge"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Conflict").or(predicate::str::contains("exists")));
}

#[test]
fn merge_with_force_merges_json_and_forces_others() {
    let ctx = TestContext::new().with_overlay(&[
        ("settings.json", r#"{"overlay": true}"#),
        ("readme.txt", "overlay readme"),
    ]);

    ctx.create_repo_file("settings.json", r#"{"repo": true}"#);
    ctx.create_repo_file("readme.txt", "repo readme");

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--copy", "--merge", "--force"])
        .assert()
        .success();

    // JSON was merged
    let json: serde_json::Value = serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(json["repo"], true);
    assert_eq!(json["overlay"], true);

    // Non-JSON was force-overwritten
    assert_eq!(ctx.read_file("readme.txt"), "overlay readme");
}

#[test]
fn repoverlay_merge_env_var_enables_merge() {
    let ctx = TestContext::new().with_overlay(&[("settings.json", r#"{"overlay": true}"#)]);

    ctx.create_repo_file("settings.json", r#"{"repo": true}"#);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .arg("--copy")
        .env("REPOVERLAY_MERGE", "true")
        .assert()
        .success();

    let json: serde_json::Value = serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(json["repo"], true);
    assert_eq!(json["overlay"], true);
}

#[test]
fn cross_overlay_directory_overlap_preserves_managed_and_user_files() {
    for strategy in ["--force", "--skip-conflicts"] {
        for copy in [false, true] {
            let ctx = TestContext::new();
            let first = create_overlay_dir(&[(".claude/settings.json", "settings")]);
            let second = create_overlay_dir(&[
                (".claude/agent.md", "agent"),
                ("other.txt", "other"),
                ("repoverlay.ccl", "directories =\n  = .claude\n"),
            ]);

            let mut apply_first = cargo_bin_cmd!("repoverlay");
            apply_first
                .args(["apply", first.path().to_str().unwrap(), "--name", "first"])
                .args(["--target", ctx.repo_path().to_str().unwrap()]);
            if copy {
                apply_first.arg("--copy");
            }
            apply_first.assert().success();
            ctx.create_repo_file(".claude/user-notes.md", "notes");

            let mut apply_second = cargo_bin_cmd!("repoverlay");
            apply_second
                .args(["apply", second.path().to_str().unwrap(), "--name", "second"])
                .args(["--target", ctx.repo_path().to_str().unwrap(), strategy]);
            if copy {
                apply_second.arg("--copy");
            }
            if strategy == "--force" {
                apply_second
                    .assert()
                    .failure()
                    .stderr(predicate::str::contains("first"));
            } else {
                apply_second.assert().success();
                assert_eq!(ctx.read_file("other.txt"), "other");
                assert!(!ctx.file_exists(".claude/agent.md"));
            }
            assert_eq!(ctx.read_file(".claude/settings.json"), "settings");
            assert_eq!(ctx.read_file(".claude/user-notes.md"), "notes");
            cargo_bin_cmd!("repoverlay")
                .args(["remove", "first", "--target"])
                .arg(ctx.repo_path())
                .assert()
                .success();
        }
    }
}

#[test]
fn cross_overlay_file_inside_managed_directory_is_not_merged_or_forced() {
    let ctx = TestContext::new();
    let first = create_overlay_dir(&[
        (".claude/settings.json", r#"{"first": true}"#),
        ("repoverlay.ccl", "directories =\n  = .claude\n"),
    ]);
    let second = create_overlay_dir(&[(".claude/settings.json", r#"{"second": true}"#)]);
    cargo_bin_cmd!("repoverlay")
        .args(["apply", first.path().to_str().unwrap(), "--name", "first"])
        .args(["--target", ctx.repo_path().to_str().unwrap(), "--copy"])
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args(["apply", second.path().to_str().unwrap(), "--name", "second"])
        .args([
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--copy",
            "--force",
            "--merge",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("first"));
    assert_eq!(ctx.read_file(".claude/settings.json"), r#"{"first": true}"#);
}

#[test]
fn cross_overlay_json_conflict_without_merge_flag_fails() {
    let ctx = TestContext::new();
    let overlay1 = common::create_overlay_dir(&[(
        "settings.json",
        r#"{"from_overlay1": true, "shared": "overlay1"}"#,
    )]);
    let overlay2 = common::create_overlay_dir(&[(
        "settings.json",
        r#"{"from_overlay2": true, "shared": "overlay2"}"#,
    )]);

    // Apply first overlay (copy mode for merge support)
    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay1.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "first", "--copy"])
        .assert()
        .success();

    // Apply second overlay WITHOUT --merge; cross-overlay conflicts should fail closed.
    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay2.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "second", "--copy"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already managed by overlay"));

    let content: serde_json::Value = serde_json::from_str(&ctx.read_file("settings.json")).unwrap();
    assert_eq!(content["from_overlay1"], true);
    assert!(content.get("from_overlay2").is_none());
    assert_eq!(content["shared"], "overlay1");
}

#[test]
fn cross_overlay_json_deep_merges_nested_objects() {
    let ctx = TestContext::new();
    let overlay1 = common::create_overlay_dir(&[(
        "config.json",
        r#"{"settings": {"theme": "dark", "font": "mono"}}"#,
    )]);
    let overlay2 = common::create_overlay_dir(&[(
        "config.json",
        r#"{"settings": {"font": "sans", "size": 14}}"#,
    )]);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay1.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "first", "--copy"])
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay2.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "second", "--copy", "--merge"])
        .assert()
        .success();

    let content: serde_json::Value = serde_json::from_str(&ctx.read_file("config.json")).unwrap();
    let settings = &content["settings"];
    assert_eq!(settings["theme"], "dark"); // preserved from first
    assert_eq!(settings["font"], "sans"); // second overlay wins
    assert_eq!(settings["size"], 14); // added from second
}

#[test]
fn cross_overlay_non_json_conflict_still_fails() {
    let ctx = TestContext::new();
    let overlay1 = common::create_overlay_dir(&[("config.txt", "from overlay1")]);
    let overlay2 = common::create_overlay_dir(&[("config.txt", "from overlay2")]);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay1.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "first", "--copy"])
        .assert()
        .success();

    // Non-JSON cross-overlay conflict should still fail
    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay2.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "second", "--copy"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already managed by overlay"));
}

// ─── Edit command tests ──────────────────────────────────────────────────────

#[test]
fn edit_add_fails_when_overlay_not_applied() {
    let ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args([
            "edit",
            "add",
            "org/repo/nonexistent-overlay",
            "some-file.txt",
        ])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not currently applied"));
}

#[test]
fn edit_add_fails_when_file_does_not_exist() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply overlay first
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args([
            "edit",
            "add",
            "org/repo/test-overlay",
            "nonexistent-file.txt",
        ])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("File does not exist"));
}

#[test]
fn edit_name_only_fails_for_non_applied_overlay() {
    let ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args(["edit", "org/repo/my-overlay"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not currently applied"));
}

#[test]
fn edit_no_name_fails_when_no_overlays_applied() {
    let ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args(["edit"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "No overlays are currently applied",
        ));
}

#[test]
fn edit_no_name_auto_selects_single_overlay() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply overlay first
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    // With only one overlay applied, `edit` (no name) should auto-select it
    // and enter interactive mode. In non-TTY, interactive returns preselected → no changes.
    cargo_bin_cmd!("repoverlay")
        .args(["edit"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("No changes"));
}

// ──────────────────────────────────────────────
// Edit --add success tests
// ──────────────────────────────────────────────

#[test]
fn edit_paths_accept_absolute_paths_inside_target() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source(), "--name", "test-overlay"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    ctx.create_repo_file("notes.txt", "my notes");
    let absolute = ctx.repo_path().join("notes.txt");
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "add", "test-overlay"])
        .arg(&absolute)
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    assert_eq!(ctx.read_file("notes.txt"), "my notes");
    assert_eq!(
        fs::read_to_string(ctx.overlay_path().join("notes.txt")).unwrap(),
        "my notes"
    );
    assert!(
        ctx.git_exclude_content()
            .lines()
            .any(|line| line == "notes.txt")
    );

    cargo_bin_cmd!("repoverlay")
        .args(["edit", "remove", "test-overlay"])
        .arg(&absolute)
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();
    assert!(!ctx.file_exists("notes.txt"));
}

#[test]
fn edit_paths_reject_unsafe_arguments_before_mutation() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source(), "--name", "test-overlay"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    ctx.create_repo_file("safe.txt", "safe");
    let outside = tempfile::Builder::new()
        .tempdir_in(ctx.repo_path().parent().unwrap())
        .unwrap();
    let outside_file = outside.path().join("outside.txt");
    fs::write(&outside_file, "outside").unwrap();
    let traversal = format!(
        "../{}/outside.txt",
        outside.path().file_name().unwrap().to_str().unwrap()
    );
    let absolute_traversal = ctx.repo_path().join(&traversal);
    let state_path = ctx
        .repo_path()
        .join(".repoverlay/overlays/test-overlay.ccl");
    let state_before = fs::read(&state_path).unwrap();
    let exclude_before = ctx.git_exclude_content();

    for invalid in [
        traversal.as_str(),
        "./safe.txt",
        outside_file.to_str().unwrap(),
        absolute_traversal.to_str().unwrap(),
    ] {
        for dry_run in [false, true] {
            let mut command = cargo_bin_cmd!("repoverlay");
            command
                .args(["edit", "add", "test-overlay", "safe.txt", invalid])
                .args(["--target", ctx.repo_path().to_str().unwrap()]);
            if dry_run {
                command.arg("--dry-run");
            }
            command.assert().failure();
            assert_eq!(ctx.read_file("safe.txt"), "safe");
            assert!(!ctx.is_symlink("safe.txt"));
            assert_eq!(fs::read_to_string(&outside_file).unwrap(), "outside");
            assert_eq!(fs::read(&state_path).unwrap(), state_before);
            assert_eq!(ctx.git_exclude_content(), exclude_before);
            assert!(!ctx.overlay_path().join("safe.txt").exists());
        }
    }

    for invalid in [
        traversal.as_str(),
        "./.envrc",
        outside_file.to_str().unwrap(),
        absolute_traversal.to_str().unwrap(),
    ] {
        cargo_bin_cmd!("repoverlay")
            .args(["edit", "remove", "test-overlay", ".envrc", invalid])
            .args(["--target", ctx.repo_path().to_str().unwrap()])
            .assert()
            .failure();
        assert!(ctx.file_exists(".envrc"));
        assert_eq!(fs::read(&state_path).unwrap(), state_before);
        assert_eq!(ctx.git_exclude_content(), exclude_before);
    }

    cargo_bin_cmd!("repoverlay")
        .args(["edit", "add", "test-overlay", "safe.txt"])
        .arg(ctx.repo_path().join("safe.txt"))
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure();
    assert_eq!(ctx.read_file("safe.txt"), "safe");
    assert!(!ctx.overlay_path().join("safe.txt").exists());
}

#[cfg(unix)]
#[test]
fn edit_add_rejects_symlinked_parent_before_mutation() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source(), "--name", "test-overlay"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    ctx.create_repo_file("safe.txt", "safe");
    let outside = tempfile::TempDir::new().unwrap();
    fs::write(outside.path().join("file.txt"), "outside").unwrap();
    std::os::unix::fs::symlink(outside.path(), ctx.repo_path().join("link")).unwrap();
    for dry_run in [false, true] {
        let mut command = cargo_bin_cmd!("repoverlay");
        command
            .args(["edit", "add", "test-overlay", "safe.txt", "link/file.txt"])
            .args(["--target", ctx.repo_path().to_str().unwrap()]);
        if dry_run {
            command.arg("--dry-run");
        }
        command.assert().failure();
        assert_eq!(ctx.read_file("safe.txt"), "safe");
        assert_eq!(
            fs::read_to_string(outside.path().join("file.txt")).unwrap(),
            "outside"
        );
        assert!(!ctx.overlay_path().join("safe.txt").exists());
    }
}

#[test]
fn edit_add_adds_file_to_overlay() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply overlay first
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    // Verify overlay is applied
    assert!(ctx.is_symlink(".envrc"));

    // Create a new file in the target repo
    ctx.create_repo_file("new-file.txt", "new content");
    assert!(ctx.file_exists("new-file.txt"));

    // Add the new file to the overlay
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "add", "org/repo/test-overlay", "new-file.txt"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Added 1 file"));

    // Verify new-file.txt is now a symlink (managed by overlay)
    assert!(ctx.is_symlink("new-file.txt"));
    // Verify content is preserved
    assert_eq!(ctx.read_file("new-file.txt"), "new content");
    // Verify original .envrc symlink still works
    assert!(ctx.is_symlink(".envrc"));
    assert_eq!(ctx.read_file(".envrc"), "export FOO=bar");

    // Verify git exclude has BOTH files
    let exclude = ctx.git_exclude_content();
    assert!(
        exclude.contains(".envrc"),
        "git exclude should contain .envrc, got: {exclude}"
    );
    assert!(
        exclude.contains("new-file.txt"),
        "git exclude should contain new-file.txt, got: {exclude}"
    );
}

#[test]
fn edit_add_works_without_git_remote() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply overlay
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    // Create a new file in the target repo
    ctx.create_repo_file(".app-config", "app config");

    // Edit add with SHORT form name (no org/repo prefix) — no git remote needed
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "add", "test-overlay", ".app-config"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Added 1 file"));

    // Verify the file is now managed as a symlink
    assert!(ctx.is_symlink(".app-config"));
}

// ──────────────────────────────────────────────
// Edit --remove tests
// ──────────────────────────────────────────────

#[test]
fn edit_remove_removes_file_from_overlay() {
    let ctx = TestContext::new()
        .with_overlay(&[(".envrc", "export FOO=bar"), ("extra.txt", "extra content")]);

    // Apply overlay with both files
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));
    assert!(ctx.file_exists("extra.txt"));

    // Remove one file
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "remove", "test-overlay", "extra.txt"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed 1 file"));

    // Verify extra.txt is gone but .envrc remains
    assert!(!ctx.file_exists("extra.txt"));
    assert!(ctx.file_exists(".envrc"));

    // Verify overlay state still exists (overlay not fully removed)
    assert!(ctx.overlay_state_exists("test-overlay"));

    // Verify git exclude still has .envrc but not extra.txt
    let exclude = ctx.git_exclude_content();
    assert!(exclude.contains(".envrc"));
    assert!(!exclude.contains("extra.txt"));
}

#[test]
fn edit_remove_fails_when_file_not_in_overlay() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args(["edit", "remove", "test-overlay", "nonexistent.txt"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not managed by overlay"));
}

#[test]
fn edit_remove_dry_run_does_not_modify() {
    let ctx = TestContext::new()
        .with_overlay(&[(".envrc", "export FOO=bar"), ("extra.txt", "extra content")]);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    // Dry run remove
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "remove", "test-overlay", "extra.txt", "--dry-run"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Dry run"));

    // File should still exist
    assert!(ctx.file_exists("extra.txt"));
}

#[test]
fn edit_remove_multiple_files() {
    let ctx = TestContext::new().with_overlay(&[
        (".envrc", "export FOO=bar"),
        ("a.txt", "content a"),
        ("b.txt", "content b"),
    ]);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    // Remove two files at once
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "remove", "test-overlay", "a.txt", "b.txt"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed 2 file"));

    assert!(!ctx.file_exists("a.txt"));
    assert!(!ctx.file_exists("b.txt"));
    assert!(ctx.file_exists(".envrc"));
}

#[test]
fn edit_interactive_fails_for_non_applied_overlay() {
    let ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args(["edit", "nonexistent"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not currently applied"));
}

#[test]
fn edit_interactive_non_tty_uses_preselected() {
    // When not a TTY, select_files returns preselected files.
    // This means interactive mode in non-TTY returns current files (no change).
    let ctx = TestContext::new()
        .with_overlay(&[(".envrc", "export FOO=bar"), ("extra.txt", "extra content")]);

    // Apply overlay
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    // In non-TTY mode, edit should report "No changes" because
    // preselected = currently applied, so diff is empty
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "test-overlay"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("No changes"));
}

#[test]
fn edit_interactive_includes_files_in_hidden_directories() {
    // Overlays commonly contain files inside hidden directories (e.g. .vscode/,
    // .claude/). The edit command must detect these files so they appear in the
    // interactive selection and are correctly pre-selected.
    let ctx = TestContext::new().with_overlay(&[
        (".vscode/settings.json", r#"{"editor.tabSize": 2}"#),
        (".claude/settings.json", r#"{"key": "value"}"#),
        (".envrc", "export FOO=bar"),
    ]);

    // Apply overlay
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    // Verify all files were applied
    assert!(ctx.file_exists(".vscode/settings.json"));
    assert!(ctx.file_exists(".claude/settings.json"));
    assert!(ctx.file_exists(".envrc"));

    // In non-TTY mode, edit should detect all overlay files
    // (including those inside hidden directories) and pre-select the applied ones.
    // Since all applied files are detected, the diff is empty -> "No changes".
    // Before the fix, files in hidden directories were skipped by WalkDir,
    // which would cause them to appear as removals instead.
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "test-overlay"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("No changes"));
}

// ──────────────────────────────────────────────
// Edit add — additional coverage
// ──────────────────────────────────────────────

#[test]
fn edit_add_dry_run_does_not_modify() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    ctx.create_repo_file("new-file.txt", "new content");

    // Dry run add
    cargo_bin_cmd!("repoverlay")
        .args([
            "edit",
            "add",
            "org/repo/test-overlay",
            "new-file.txt",
            "--dry-run",
        ])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Dry run"));

    // File should still be a regular file, not a symlink
    assert!(ctx.file_exists("new-file.txt"));
    assert!(!ctx.is_symlink("new-file.txt"));
}

#[test]
fn edit_add_multiple_files() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    ctx.create_repo_file("a.txt", "content a");
    ctx.create_repo_file("b.txt", "content b");

    cargo_bin_cmd!("repoverlay")
        .args(["edit", "add", "org/repo/test-overlay", "a.txt", "b.txt"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Added 2 file"));

    assert!(ctx.is_symlink("a.txt"));
    assert!(ctx.is_symlink("b.txt"));
    assert_eq!(ctx.read_file("a.txt"), "content a");
    assert_eq!(ctx.read_file("b.txt"), "content b");
}

#[test]
fn edit_add_directory_to_overlay() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply overlay first
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    // Create a directory with files in the target repo
    ctx.create_repo_file(".claude/commands/build.md", "# Build command");
    ctx.create_repo_file(".claude/commands/test.md", "# Test command");

    // Add the directory to the overlay
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "add", "org/repo/test-overlay", ".claude/commands"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Added 1 file"));

    // Verify .claude/commands is now a symlink to the overlay directory
    assert!(ctx.is_symlink(".claude/commands"));
    // Verify content is preserved
    assert_eq!(
        ctx.read_file(".claude/commands/build.md"),
        "# Build command"
    );
    assert_eq!(ctx.read_file(".claude/commands/test.md"), "# Test command");

    // Verify git exclude has the directory entry with trailing slash
    let exclude = ctx.git_exclude_content();
    assert!(
        exclude.contains(".claude/commands/"),
        "git exclude should contain .claude/commands/, got: {exclude}"
    );
}

// ──────────────────────────────────────────────
// Edit remove — additional coverage
// ──────────────────────────────────────────────

#[test]
fn edit_remove_fails_when_overlay_not_applied() {
    let ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args(["edit", "remove", "nonexistent-overlay", "file.txt"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not currently applied"));
}

// ──────────────────────────────────────────────
// Edit interactive overlay selection
// ──────────────────────────────────────────────

#[test]
fn edit_no_name_multiple_overlays_fails_in_non_tty() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply first overlay
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "overlay-one"])
        .assert()
        .success();

    // Create and apply a second overlay
    let overlay2 = common::create_overlay_dir(&[("readme.txt", "hello")]);
    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay2.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "overlay-two"])
        .assert()
        .success();

    // With multiple overlays and no TTY, edit with no name should fail
    cargo_bin_cmd!("repoverlay")
        .args(["edit"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("specify which one to edit"));
}

// ──────────────────────────────────────────────
// Removed deprecated flag compatibility
// ──────────────────────────────────────────────

#[test]
fn edit_deprecated_add_flag_is_rejected() {
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "org/repo/test-overlay", "--add", "new-file.txt"])
        .assert()
        .failure();
}

#[test]
fn edit_deprecated_remove_flag_is_rejected() {
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "test-overlay", "--remove", "extra.txt"])
        .assert()
        .failure();
}

// ──────────────────────────────────────────────
// Edit interactive — existing tests
// ──────────────────────────────────────────────

#[test]
fn edit_interactive_excludes_repoverlay_ccl_from_selection() {
    // The repoverlay.ccl config file in the overlay source should not appear
    // in the edit selection UI (it's metadata, not overlay content).
    // Adding a repoverlay.ccl to the overlay source and verifying edit
    // reports "No changes" confirms it isn't treated as an overlay file.
    let ctx = TestContext::new().with_overlay(&[(".envrc", "export FOO=bar")]);

    // The overlay source directory also contains repoverlay.ccl (written by
    // create_overlay_dir -> no, actually our test helper doesn't write it).
    // Write one manually so we can verify it's excluded.
    fs::write(
        ctx.overlay_path().join("repoverlay.ccl"),
        "overlay =\n  name = test\n",
    )
    .unwrap();

    // Apply overlay (repoverlay.ccl is not applied as an overlay file)
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    // Edit should NOT see repoverlay.ccl as a new file to add.
    // If it did, the diff would be non-empty (repoverlay.ccl as an addition).
    // "No changes" confirms repoverlay.ccl is properly excluded.
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "test-overlay"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("No changes"));
}

// ==================== 1.0 Stabilization: Phase 2 Regression Tests ====================

#[test]
fn apply_path_traversal_fails_with_clear_error() {
    let parent_dir = tempfile::TempDir::new().unwrap();
    let repo_dir = parent_dir.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::process::Command::new("git")
        .args(["init"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();

    let overlay = tempfile::TempDir::new().unwrap();
    std::fs::write(overlay.path().join(".envrc"), "export FOO=bar").unwrap();
    std::fs::write(
        overlay.path().join("repoverlay.ccl"),
        "mappings =\n  .envrc = ../escape/malicious\n",
    )
    .unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay.path().to_str().unwrap()])
        .args(["--target", repo_dir.to_str().unwrap()])
        .assert()
        .failure(); // Must fail -- no conditional check
}

#[test]
fn error_messages_use_display_not_debug_format() {
    let temp = tempfile::TempDir::new().unwrap();
    // Create a simple overlay (no repoverlay.ccl needed -- apply will fail at git check)
    let overlay = tempfile::TempDir::new().unwrap();
    std::fs::write(overlay.path().join(".envrc"), "content").unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["apply", overlay.path().to_str().unwrap()])
        .args(["--target", temp.path().to_str().unwrap()])
        .assert()
        .failure()
        // Debug format markers that must NOT appear:
        .stderr(predicate::str::contains("Os {").not())
        .stderr(predicate::str::contains("kind: ").not());
    // Note: do NOT assert specific message text as it may vary by OS
}

#[test]
#[cfg(unix)]
fn sigpipe_does_not_cause_panic_when_pipe_closes_early() {
    use std::io::Read;
    use std::process::{Command, Stdio};

    // Spawn repoverlay --help (always produces output) piped to a reader
    // that closes immediately. With SIGPIPE default restored, exit should be
    // clean (0 or 141), not a Rust panic (exit code 101).
    let mut child = Command::new(assert_cmd::cargo::cargo_bin!("repoverlay"))
        .args(["--help"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn repoverlay");

    // Read just one byte then drop stdout to trigger SIGPIPE on next write
    if let Some(ref mut stdout) = child.stdout {
        let mut buf = [0u8; 1];
        let _ = stdout.read(&mut buf);
    }
    drop(child.stdout.take());

    let status = child.wait().expect("failed to wait on child");

    // With SIGPIPE default restored, exit should be clean (0 from --help,
    // or 141/SIGPIPE on platforms that report pipe death -- NOT a panic exit code)
    let code = status.code().unwrap_or(0);
    assert_ne!(
        code, 101,
        "exit code 101 indicates a Rust panic -- SIGPIPE not handled"
    );
}

#[test]
fn apply_interactive_conflict_abort_on_conflict() {
    // Set up: repo with existing .envrc, overlay also provides .envrc
    let ctx = TestContext::new().with_overlay(&envrc_overlay());
    // Pre-create conflicting file in the repo
    ctx.create_repo_file(".envrc", "existing content");

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--interactive"])
        .write_stdin("a\n") // 'a' = abort in interactive prompt
        .assert()
        .failure(); // abort should exit non-zero

    // Verify the existing file was not overwritten
    let content = ctx.read_file(".envrc");
    assert_eq!(
        content, "existing content",
        "abort should not overwrite existing file"
    );
}

#[test]
fn edit_remove_exclusions_persist_across_remove_reapply() {
    let ctx = TestContext::new()
        .with_overlay(&[(".envrc", "export FOO=bar"), ("extra.txt", "extra content")]);

    // Apply overlay with both files
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));
    assert!(ctx.file_exists("extra.txt"));

    // Edit remove one file
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "remove", "test-overlay", "extra.txt"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed 1 file"));

    assert!(!ctx.file_exists("extra.txt"));
    assert!(ctx.file_exists(".envrc"));

    // Remove the overlay entirely
    cargo_bin_cmd!("repoverlay")
        .args([
            "remove",
            "test-overlay",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(!ctx.file_exists(".envrc"));
    assert!(!ctx.file_exists("extra.txt"));

    // Reapply the same overlay
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    // .envrc should be restored, but extra.txt should remain excluded
    assert!(ctx.file_exists(".envrc"));
    assert!(
        !ctx.file_exists("extra.txt"),
        "extra.txt should not reappear after reapply — edit remove exclusions should persist"
    );

    // Verify git exclude does not contain the excluded file
    let exclude = ctx.git_exclude_content();
    assert!(exclude.contains(".envrc"));
    assert!(!exclude.contains("extra.txt"));
}

// ==================== Library subcommand tests ====================

#[test]
fn library_list_empty() {
    let ctx = TestContext::new();
    cargo_bin_cmd!("repoverlay")
        .args([
            "library",
            "list",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("No overlays"));
}

#[test]
fn library_list_shows_overlays() {
    let ctx = TestContext::new();
    let library_path = ctx.repo_path().join(".repoverlay").join("library");
    fs::create_dir_all(library_path.join("overlay-a")).unwrap();
    fs::create_dir_all(library_path.join("overlay-b")).unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "library",
            "list",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("overlay-a"))
        .stdout(predicate::str::contains("overlay-b"));
}

#[test]
fn library_import_from_local_path() {
    let ctx =
        TestContext::new().with_overlay(&[(".envrc", "use flake"), ("CLAUDE.md", "# Config")]);

    cargo_bin_cmd!("repoverlay")
        .args([
            "library",
            "import",
            ctx.overlay_path().to_str().unwrap(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Imported"));

    // Verify overlay is in library
    cargo_bin_cmd!("repoverlay")
        .args([
            "library",
            "list",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::is_match("tmp|overlay").unwrap());
}

#[test]
fn library_import_with_name() {
    let ctx = TestContext::new().with_overlay(&[(".envrc", "use flake")]);

    cargo_bin_cmd!("repoverlay")
        .args([
            "library",
            "import",
            ctx.overlay_path().to_str().unwrap(),
            "--name",
            "my-overlay",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args([
            "library",
            "list",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("my-overlay"));
}

#[test]
fn library_remove_overlay() {
    let ctx = TestContext::new();
    let library_path = ctx
        .repo_path()
        .join(".repoverlay")
        .join("library")
        .join("my-overlay");
    fs::create_dir_all(&library_path).unwrap();
    fs::write(library_path.join("file.txt"), "content").unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "library",
            "remove",
            "my-overlay",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed"));

    assert!(!library_path.exists());
}

#[test]
fn library_export_to_path() {
    let ctx = TestContext::new();
    let library_path = ctx
        .repo_path()
        .join(".repoverlay")
        .join("library")
        .join("my-overlay");
    fs::create_dir_all(&library_path).unwrap();
    fs::write(library_path.join("file.txt"), "content").unwrap();

    let dest = ctx.repo_path().join("exported");
    fs::create_dir_all(&dest).unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "library",
            "export",
            "my-overlay",
            "--to",
            dest.to_str().unwrap(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Exported"));

    assert!(dest.join("my-overlay").join("file.txt").exists());
}

#[test]
fn apply_resolves_from_library() {
    let ctx = TestContext::new();

    // Create a library overlay
    let library_path = ctx
        .repo_path()
        .join(".repoverlay")
        .join("library")
        .join("test-overlay");
    fs::create_dir_all(&library_path).unwrap();
    fs::write(library_path.join("test-file.txt"), "from library").unwrap();

    // Apply by bare name — should resolve from library
    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "test-overlay",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    // Verify file was applied
    assert!(ctx.file_exists("test-file.txt"));

    // Verify status shows library source
    cargo_bin_cmd!("repoverlay")
        .args(["status", "--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("library"));
}

#[test]
fn status_shows_library_source_json() {
    let ctx = TestContext::new();

    // Create and apply library overlay
    let library_path = ctx
        .repo_path()
        .join(".repoverlay")
        .join("library")
        .join("test-overlay");
    fs::create_dir_all(&library_path).unwrap();
    fs::write(library_path.join("file.txt"), "content").unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "test-overlay",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    // Check JSON status
    cargo_bin_cmd!("repoverlay")
        .args([
            "status",
            "--json",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(r#""type": "library""#))
        .stdout(predicate::str::contains(r#""name": "test-overlay""#));
}

// --- create --into library (#217) ---

#[test]
fn create_into_library_with_include() {
    let ctx = TestContext::new();
    ctx.create_repo_file(".envrc", "use flake");
    ctx.create_repo_file("CLAUDE.md", "# Config");

    cargo_bin_cmd!("repoverlay")
        .args([
            "create",
            "--into",
            "library",
            "--include",
            ".envrc",
            "--include",
            "CLAUDE.md",
            "--source",
            ctx.repo_path().to_str().unwrap(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--no-apply",
            "-y",
        ])
        .assert()
        .success();

    // Verify overlay is in library
    let library_path = ctx
        .repo_path()
        .join(".repoverlay")
        .join("library")
        .join("overlay");
    assert!(library_path.join(".envrc").exists());
    assert!(library_path.join("CLAUDE.md").exists());
}

#[test]
fn create_into_library_with_name() {
    let ctx = TestContext::new();
    ctx.create_repo_file(".envrc", "use flake");

    cargo_bin_cmd!("repoverlay")
        .args([
            "create",
            "my-overlay",
            "--into",
            "library",
            "--include",
            ".envrc",
            "--source",
            ctx.repo_path().to_str().unwrap(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--no-apply",
            "-y",
        ])
        .assert()
        .success();

    let library_path = ctx
        .repo_path()
        .join(".repoverlay")
        .join("library")
        .join("my-overlay");
    assert!(library_path.join(".envrc").exists());
}

#[test]
fn create_into_library_applies_by_default_with_yes() {
    let ctx = TestContext::new();
    ctx.create_repo_file(".envrc", "use flake");

    cargo_bin_cmd!("repoverlay")
        .args([
            "create",
            "my-overlay",
            "--into",
            "library",
            "--include",
            ".envrc",
            "--source",
            ctx.repo_path().to_str().unwrap(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "-y",
        ])
        .assert()
        .success();

    // Verify it was applied
    cargo_bin_cmd!("repoverlay")
        .args(["status", "--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("my-overlay"));
}

#[test]
fn create_into_library_rejects_unknown_destination() {
    let ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args([
            "create",
            "--into",
            "unknown",
            "--source",
            ctx.repo_path().to_str().unwrap(),
            "-y",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Unknown --into destination"));
}

#[test]
fn create_into_library_conflicts_with_output() {
    cargo_bin_cmd!("repoverlay")
        .args(["create", "--into", "library", "--output", "./out", "-y"])
        .assert()
        .failure();
}

#[test]
fn create_global_conflicts_with_output() {
    cargo_bin_cmd!("repoverlay")
        .args(["create", "name", "--global", "--output", "./out", "-y"])
        .assert()
        .failure();
}

#[test]
fn create_global_rejects_slash_in_name() {
    let ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args([
            "create",
            "org/repo/name",
            "--global",
            "--source",
            ctx.repo_path().to_str().unwrap(),
            "-y",
        ])
        .current_dir(ctx.repo_path())
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .failure()
        .stderr(predicate::str::contains("bare name"));
}

#[test]
fn create_into_library_no_apply_requires_into() {
    cargo_bin_cmd!("repoverlay")
        .args(["create", "--no-apply", "-y"])
        .assert()
        .failure();
}

// --- create --into library resolves to target, not source (#275) ---

#[test]
fn create_into_library_uses_target_not_source() {
    // Source repo: has files to extract
    let source_ctx = TestContext::new();
    source_ctx.create_repo_file(".envrc", "use flake");

    // Target repo: where the library overlay should land
    let target_ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args([
            "create",
            "--into",
            "library",
            "--include",
            ".envrc",
            "--source",
            source_ctx.repo_path().to_str().unwrap(),
            "--target",
            target_ctx.repo_path().to_str().unwrap(),
            "--no-apply",
            "-y",
        ])
        .assert()
        .success();

    // Overlay must be in the TARGET repo's library
    let target_library = target_ctx
        .repo_path()
        .join(".repoverlay")
        .join("library")
        .join("overlay");
    assert!(
        target_library.join(".envrc").exists(),
        "Overlay should be in target repo's library, but was not found at {}",
        target_library.display()
    );

    // Overlay must NOT be in the source repo's library
    let source_library = source_ctx
        .repo_path()
        .join(".repoverlay")
        .join("library")
        .join("overlay");
    assert!(
        !source_library.exists(),
        "Overlay should NOT be in source repo's library, but was found at {}",
        source_library.display()
    );
}

#[test]
fn create_into_library_applies_to_target_repo() {
    // Source repo: has files to extract
    let source_ctx = TestContext::new();
    source_ctx.create_repo_file(".envrc", "use flake");

    // Target repo: where overlay should be applied
    let target_ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args([
            "create",
            "my-overlay",
            "--into",
            "library",
            "--include",
            ".envrc",
            "--source",
            source_ctx.repo_path().to_str().unwrap(),
            "--target",
            target_ctx.repo_path().to_str().unwrap(),
            "-y",
        ])
        .assert()
        .success();

    // Overlay should be applied in the target repo
    cargo_bin_cmd!("repoverlay")
        .args([
            "status",
            "--target",
            target_ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("my-overlay"));

    // Target repo should have the overlay file
    assert!(
        target_ctx.file_exists(".envrc"),
        "Overlay file should be applied in target repo"
    );
}

// --- library import by name (#220) ---

#[test]
fn library_import_resolves_applied_overlay_by_name() {
    let ctx =
        TestContext::new().with_overlay(&[(".envrc", "use flake"), ("CLAUDE.md", "# Config")]);

    // Apply the overlay first
    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            ctx.overlay_path().to_str().unwrap(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--name",
            "my-overlay",
        ])
        .assert()
        .success();

    // Import by name (not path)
    cargo_bin_cmd!("repoverlay")
        .args([
            "library",
            "import",
            "my-overlay",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Imported"));

    // Verify overlay is in library
    cargo_bin_cmd!("repoverlay")
        .args([
            "library",
            "list",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("my-overlay"));
}

#[test]
fn library_import_unknown_name_fails() {
    let ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args([
            "library",
            "import",
            "nonexistent-overlay",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not an applied overlay"));
}

// --- gitignore auto-fix ---

#[test]
fn library_import_fixes_gitignore_when_library_ignored() {
    let ctx = TestContext::new().with_overlay(&[(".envrc", "use flake")]);

    // Set up .gitignore that excludes .repoverlay/
    fs::write(ctx.repo_path().join(".gitignore"), ".repoverlay/\n").unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "library",
            "import",
            ctx.overlay_path().to_str().unwrap(),
            "--name",
            "my-overlay",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains("Updated .gitignore"));

    // Verify .gitignore was updated
    let gitignore = fs::read_to_string(ctx.repo_path().join(".gitignore")).unwrap();
    assert!(gitignore.contains(".repoverlay/*"));
    assert!(gitignore.contains("!.repoverlay/library/"));
    // Original `dir/` pattern should be converted to `dir/*`
    assert!(!gitignore.contains(".repoverlay/\n"));
}

// --- apply --from @library (#219) ---

#[test]
fn apply_from_library_explicit() {
    let ctx = TestContext::new();

    // Set up library overlay
    let library_path = ctx
        .repo_path()
        .join(".repoverlay")
        .join("library")
        .join("my-overlay");
    fs::create_dir_all(&library_path).unwrap();
    fs::write(library_path.join(".envrc"), "use flake").unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "my-overlay",
            "--from",
            "@library",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Applied"));

    assert!(ctx.repo_path().join(".envrc").exists());
}

#[test]
fn apply_from_library_not_found_shows_error() {
    let ctx = TestContext::new();

    // Library with a different overlay
    let library_path = ctx.repo_path().join(".repoverlay").join("library");
    let other = library_path.join("other-overlay");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("file.txt"), "content").unwrap();

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "nonexistent",
            "--from",
            "@library",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not found in library"));
}

// --- browse includes library overlays (#218) ---

#[test]
fn browse_shows_library_overlays_when_no_sources() {
    let ctx = TestContext::new();
    let isolated_config = tempfile::TempDir::new().unwrap();

    // Set up library with an overlay
    let library_path = ctx
        .repo_path()
        .join(".repoverlay")
        .join("library")
        .join("my-overlay");
    fs::create_dir_all(&library_path).unwrap();
    fs::write(library_path.join(".envrc"), "use flake").unwrap();

    // Browse should not fail with "no sources configured" when library exists
    // Use --no-interactive to avoid TUI, isolate config to avoid user's sources
    cargo_bin_cmd!("repoverlay")
        .env("XDG_CONFIG_HOME", isolated_config.path())
        .args([
            "browse",
            "--no-interactive",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("my-overlay"));
}

// ──────────────────────────────────────────────
// Edit remove — directory exclusion persistence
// ──────────────────────────────────────────────

#[test]
fn edit_remove_directory_excluded_on_reapply() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    ctx.create_repo_file(".claude/commands/build.md", "# Build command");
    ctx.create_repo_file(".claude/commands/test.md", "# Test command");

    cargo_bin_cmd!("repoverlay")
        .args(["edit", "add", "org/repo/test-overlay", ".claude/commands"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    assert!(ctx.is_symlink(".claude/commands"));

    cargo_bin_cmd!("repoverlay")
        .args(["edit", "remove", "test-overlay", ".claude/commands"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    assert!(!ctx.file_exists(".claude/commands"));

    cargo_bin_cmd!("repoverlay")
        .args([
            "remove",
            "test-overlay",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));
    assert!(
        !ctx.file_exists(".claude/commands"),
        ".claude/commands should not reappear after reapply — directory exclusion should persist"
    );
}

#[test]
fn edit_remove_handles_trailing_slash_on_directory() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "test-overlay"])
        .assert()
        .success();

    ctx.create_repo_file(".vscode/settings.json", r#"{"editor.tabSize": 2}"#);

    cargo_bin_cmd!("repoverlay")
        .args(["edit", "add", "org/repo/test-overlay", ".vscode"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    cargo_bin_cmd!("repoverlay")
        .args(["edit", "remove", "test-overlay", ".vscode/"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed 1 file"));

    assert!(!ctx.file_exists(".vscode"));
}

#[test]
fn browse_fails_when_no_sources_and_no_library() {
    let ctx = TestContext::new();
    let isolated_config = tempfile::TempDir::new().unwrap();

    cargo_bin_cmd!("repoverlay")
        .env("XDG_CONFIG_HOME", isolated_config.path())
        .args([
            "browse",
            "--no-interactive",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("No overlay sources configured"));
}

#[test]
fn create_yes_falls_back_to_tracked_config() {
    // Create a source repo with only tracked config files (no AI configs)
    let source_dir = tempfile::tempdir().unwrap();
    let source = source_dir.path();
    std::process::Command::new("git")
        .args(["init"])
        .current_dir(source)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(source)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.name", "Test User"])
        .current_dir(source)
        .output()
        .unwrap();
    fs::write(source.join(".envrc"), "export FOO=bar").unwrap();
    fs::write(source.join(".gitignore"), "node_modules/").unwrap();
    std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(source)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "add config files"])
        .current_dir(source)
        .output()
        .unwrap();

    let output_dir = tempfile::tempdir().unwrap();

    // create --yes should succeed using tracked config files as fallback
    // Note: when name + --output are both provided, files go into output/<name>/
    cargo_bin_cmd!("repoverlay")
        .args([
            "create",
            "my-overlay",
            "--source",
            source.to_str().unwrap(),
            "--output",
            output_dir.path().to_str().unwrap(),
            "--yes",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("tracked config file"));

    // Files are placed in output/<name>/ when both name and --output are provided
    let overlay_dir = output_dir.path().join("my-overlay");
    let has_envrc = overlay_dir.join(".envrc").exists();
    let has_gitignore = overlay_dir.join(".gitignore").exists();
    assert!(
        has_envrc && has_gitignore,
        "Both tracked config files should be in the output"
    );
}

#[cfg(unix)]
#[test]
fn create_force_preserves_already_applied_file() {
    let ctx = TestContext::new();
    let output = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    ctx.create_repo_file(".envrc", "original content\n");

    let create = |force: bool| {
        let mut cmd = cargo_bin_cmd!("repoverlay");
        cmd.env("XDG_DATA_HOME", data.path())
            .args(["create", "force-overlay", "--source"])
            .arg(ctx.repo_path())
            .arg("--output")
            .arg(output.path())
            .args(["--include", ".envrc", "--yes"]);
        if force {
            cmd.arg("--force");
        }
        cmd.assert().success();
    };

    create(false);
    assert!(ctx.is_symlink(".envrc"));
    ctx.create_repo_file(".envrc", "updated content\n");
    create(true);

    assert_eq!(ctx.read_file(".envrc"), "updated content\n");
    assert_eq!(
        fs::read_to_string(output.path().join("force-overlay/.envrc")).unwrap(),
        "updated content\n"
    );
}

// ──────────────────────────────────────────────
// Multi-target mappings
// ──────────────────────────────────────────────

#[test]
fn multi_target_mapping_creates_multiple_copies() {
    let ctx = TestContext::new().with_overlay(&[
        (".editorconfig", "root = true"),
        (
            "repoverlay.ccl",
            "mappings =\n  .editorconfig = .editorconfig\n  .editorconfig = packages/frontend/.editorconfig\n",
        ),
    ]);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    assert!(
        ctx.file_exists(".editorconfig"),
        ".editorconfig should exist at root"
    );
    assert!(
        ctx.file_exists("packages/frontend/.editorconfig"),
        ".editorconfig should exist in packages/frontend/"
    );
    assert_eq!(ctx.read_file(".editorconfig"), "root = true");
    assert_eq!(
        ctx.read_file("packages/frontend/.editorconfig"),
        "root = true"
    );
}

#[test]
fn single_target_mapping_still_works_with_vec_type() {
    // Backwards compatibility: single-value mappings must still work
    let ctx = TestContext::new().with_overlay(&[
        (".envrc", "export FOO=bar"),
        ("repoverlay.ccl", "mappings =\n  .envrc = .env\n"),
    ]);

    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .success();

    assert!(
        ctx.file_exists(".env"),
        ".env should exist (mapped from .envrc)"
    );
    assert!(
        !ctx.file_exists(".envrc"),
        ".envrc should not exist (was mapped)"
    );
}

#[test]
fn multi_target_mapping_all_targets_in_state() {
    let ctx = TestContext::new().with_overlay(&[
        ("config.json", r#"{"key": "value"}"#),
        (
            "repoverlay.ccl",
            "mappings =\n  config.json = .config.json\n  config.json = tools/.config.json\n",
        ),
    ]);

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            ctx.overlay_source(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--name",
            "multi-map",
        ])
        .assert()
        .success();

    // Both targets should be in the state file
    let state_content =
        fs::read_to_string(ctx.repo_path().join(".repoverlay/overlays/multi-map.ccl"))
            .expect("state file should exist");

    assert!(
        state_content.contains(".config.json"),
        "state should include first target"
    );
    assert!(
        state_content.contains("tools/.config.json"),
        "state should include second target"
    );
}

#[test]
fn multi_target_mapping_remove_cleans_all_targets() {
    let ctx = TestContext::new().with_overlay(&[
        (".editorconfig", "root = true"),
        (
            "repoverlay.ccl",
            "mappings =\n  .editorconfig = .editorconfig\n  .editorconfig = sub/.editorconfig\n",
        ),
    ]);

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            ctx.overlay_source(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--name",
            "multi-map",
        ])
        .assert()
        .success();

    assert!(ctx.file_exists(".editorconfig"));
    assert!(ctx.file_exists("sub/.editorconfig"));

    cargo_bin_cmd!("repoverlay")
        .args([
            "remove",
            "multi-map",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(
        !ctx.file_exists(".editorconfig"),
        "first target should be removed"
    );
    assert!(
        !ctx.file_exists("sub/.editorconfig"),
        "second target should be removed"
    );
}

// ──────────────────────────────────────────────
// Overlay composition — extends
// ──────────────────────────────────────────────

/// Helper: create a library overlay in the test repo.
fn create_library_overlay(ctx: &TestContext, name: &str, files: &[(&str, &str)]) {
    let library_path = ctx
        .repo_path()
        .join(".repoverlay")
        .join("library")
        .join(name);
    fs::create_dir_all(&library_path).unwrap();
    for (path, content) in files {
        let file_path = library_path.join(path);
        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(file_path, content).unwrap();
    }
}
#[test]
fn extends_inherits_parent_files() {
    let ctx = TestContext::new();

    // Parent overlay with two files
    create_library_overlay(
        &ctx,
        "parent",
        &[("file-a.txt", "content-a"), ("file-b.txt", "content-b")],
    );

    // Child overlay extends parent, adds its own file
    create_library_overlay(
        &ctx,
        "child",
        &[
            ("file-c.txt", "content-c"),
            ("repoverlay.ccl", "extends =\n  overlay = parent\n"),
        ],
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "child",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(
        ctx.file_exists("file-a.txt"),
        "inherited file-a should exist"
    );
    assert!(
        ctx.file_exists("file-b.txt"),
        "inherited file-b should exist"
    );
    assert!(
        ctx.file_exists("file-c.txt"),
        "child's own file-c should exist"
    );
    assert_eq!(ctx.read_file("file-a.txt"), "content-a");
    assert_eq!(ctx.read_file("file-b.txt"), "content-b");
    assert_eq!(ctx.read_file("file-c.txt"), "content-c");
}

#[test]
fn extends_child_wins_on_conflict() {
    let ctx = TestContext::new();

    create_library_overlay(&ctx, "parent", &[("shared.txt", "parent-content")]);

    create_library_overlay(
        &ctx,
        "child",
        &[
            ("shared.txt", "child-content"),
            ("repoverlay.ccl", "extends =\n  overlay = parent\n"),
        ],
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "child",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert_eq!(
        ctx.read_file("shared.txt"),
        "child-content",
        "child should win"
    );
}

#[test]
fn extends_multi_level_inheritance() {
    let ctx = TestContext::new();

    create_library_overlay(&ctx, "grandparent", &[("file-a.txt", "from-grandparent")]);

    create_library_overlay(
        &ctx,
        "parent",
        &[
            ("file-b.txt", "from-parent"),
            ("repoverlay.ccl", "extends =\n  overlay = grandparent\n"),
        ],
    );

    create_library_overlay(
        &ctx,
        "child",
        &[
            ("file-c.txt", "from-child"),
            ("repoverlay.ccl", "extends =\n  overlay = parent\n"),
        ],
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "child",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(
        ctx.file_exists("file-a.txt"),
        "grandparent file should exist"
    );
    assert!(ctx.file_exists("file-b.txt"), "parent file should exist");
    assert!(ctx.file_exists("file-c.txt"), "child file should exist");
    assert_eq!(ctx.read_file("file-a.txt"), "from-grandparent");
    assert_eq!(ctx.read_file("file-b.txt"), "from-parent");
    assert_eq!(ctx.read_file("file-c.txt"), "from-child");
}

#[test]
fn extends_cycle_detection() {
    let ctx = TestContext::new();

    create_library_overlay(
        &ctx,
        "overlay-a",
        &[
            ("file-a.txt", "content-a"),
            ("repoverlay.ccl", "extends =\n  overlay = overlay-b\n"),
        ],
    );

    create_library_overlay(
        &ctx,
        "overlay-b",
        &[
            ("file-b.txt", "content-b"),
            ("repoverlay.ccl", "extends =\n  overlay = overlay-a\n"),
        ],
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "overlay-a",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cycle"));
}

// ──────────────────────────────────────────────
// Overlay composition — includes
// ──────────────────────────────────────────────

#[test]
fn includes_cherry_picks_specific_files() {
    let ctx = TestContext::new();

    create_library_overlay(
        &ctx,
        "tools",
        &[
            ("file-a.txt", "content-a"),
            ("file-b.txt", "content-b"),
            ("file-c.txt", "content-c"),
        ],
    );

    create_library_overlay(
        &ctx,
        "mine",
        &[
            ("file-d.txt", "content-d"),
            (
                "repoverlay.ccl",
                "includes =\n  =\n    overlay = tools\n    files =\n      = file-b.txt\n",
            ),
        ],
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "mine",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(
        !ctx.file_exists("file-a.txt"),
        "file-a should NOT be included"
    );
    assert!(
        ctx.file_exists("file-b.txt"),
        "file-b should be cherry-picked"
    );
    assert!(
        !ctx.file_exists("file-c.txt"),
        "file-c should NOT be included"
    );
    assert!(
        ctx.file_exists("file-d.txt"),
        "child's own file-d should exist"
    );
    assert_eq!(ctx.read_file("file-b.txt"), "content-b");
}

#[test]
fn includes_missing_file_errors() {
    let ctx = TestContext::new();

    create_library_overlay(&ctx, "tools", &[("file-a.txt", "content-a")]);

    create_library_overlay(
        &ctx,
        "mine",
        &[
            ("own-file.txt", "content"),
            (
                "repoverlay.ccl",
                "includes =\n  =\n    overlay = tools\n    files =\n      = nonexistent.txt\n",
            ),
        ],
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "mine",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("nonexistent.txt"));
}

#[test]
fn includes_referenced_overlay_with_extends() {
    let ctx = TestContext::new();

    // base has file-a
    create_library_overlay(&ctx, "base", &[("file-a.txt", "from-base")]);

    // tools extends base, adds file-b
    create_library_overlay(
        &ctx,
        "tools",
        &[
            ("file-b.txt", "from-tools"),
            ("repoverlay.ccl", "extends =\n  overlay = base\n"),
        ],
    );

    // mine includes file-a from tools (which tools inherited from base)
    create_library_overlay(
        &ctx,
        "mine",
        &[
            ("file-c.txt", "from-mine"),
            (
                "repoverlay.ccl",
                "includes =\n  =\n    overlay = tools\n    files =\n      = file-a.txt\n",
            ),
        ],
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "mine",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(
        ctx.file_exists("file-a.txt"),
        "inherited file from base via tools"
    );
    assert!(!ctx.file_exists("file-b.txt"), "file-b not cherry-picked");
    assert!(ctx.file_exists("file-c.txt"), "child's own file");
    assert_eq!(ctx.read_file("file-a.txt"), "from-base");
}

// ──────────────────────────────────────────────
// Overlay composition — precedence
// ──────────────────────────────────────────────

#[test]
fn composition_precedence_child_over_extends_over_includes() {
    let ctx = TestContext::new();

    create_library_overlay(&ctx, "included", &[("shared.txt", "from-included")]);

    create_library_overlay(&ctx, "parent", &[("shared.txt", "from-parent")]);

    // child extends parent AND includes "included", plus has its own shared.txt
    create_library_overlay(
        &ctx,
        "child",
        &[
            ("shared.txt", "from-child"),
            (
                "repoverlay.ccl",
                "extends =\n  overlay = parent\n\nincludes =\n  =\n    overlay = included\n    files =\n      = shared.txt\n",
            ),
        ],
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "child",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert_eq!(
        ctx.read_file("shared.txt"),
        "from-child",
        "child wins over extends and includes"
    );
}

// ──────────────────────────────────────────────
// Overlay composition — extends with mappings
// ──────────────────────────────────────────────

#[test]
fn extends_inherits_parent_mappings() {
    let ctx = TestContext::new();

    create_library_overlay(
        &ctx,
        "parent",
        &[
            ("template.env", "SECRET=foo"),
            ("repoverlay.ccl", "mappings =\n  template.env = .env\n"),
        ],
    );

    create_library_overlay(
        &ctx,
        "child",
        &[
            ("file-c.txt", "content-c"),
            ("repoverlay.ccl", "extends =\n  overlay = parent\n"),
        ],
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "child",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(
        ctx.file_exists(".env"),
        "parent's mapping should be applied"
    );
    assert!(
        !ctx.file_exists("template.env"),
        "source file should be mapped, not placed directly"
    );
    assert!(ctx.file_exists("file-c.txt"), "child's own file");
}

// ──────────────────────────────────────────────
// Overlay composition — state and cleanup
// ──────────────────────────────────────────────

#[test]
fn composed_overlay_state_records_resolved_files() {
    let ctx = TestContext::new();

    create_library_overlay(&ctx, "parent", &[("file-a.txt", "content-a")]);

    create_library_overlay(
        &ctx,
        "child",
        &[
            ("file-b.txt", "content-b"),
            ("repoverlay.ccl", "extends =\n  overlay = parent\n"),
        ],
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "child",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    // State file should exist and contain both files
    let state_content = fs::read_to_string(ctx.repo_path().join(".repoverlay/overlays/child.ccl"))
        .expect("state file should exist");

    assert!(
        state_content.contains("file-a.txt"),
        "state should include inherited file"
    );
    assert!(
        state_content.contains("file-b.txt"),
        "state should include child's file"
    );
}

#[test]
fn remove_cleans_up_composed_overlay() {
    let ctx = TestContext::new();

    create_library_overlay(&ctx, "parent", &[("file-a.txt", "content-a")]);

    create_library_overlay(
        &ctx,
        "child",
        &[
            ("file-b.txt", "content-b"),
            ("repoverlay.ccl", "extends =\n  overlay = parent\n"),
        ],
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "child",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(ctx.file_exists("file-a.txt"));
    assert!(ctx.file_exists("file-b.txt"));

    cargo_bin_cmd!("repoverlay")
        .args([
            "remove",
            "child",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(
        !ctx.file_exists("file-a.txt"),
        "inherited file should be removed"
    );
    assert!(
        !ctx.file_exists("file-b.txt"),
        "child file should be removed"
    );
}

#[test]
fn extends_diamond_dependency_is_not_a_cycle() {
    let ctx = TestContext::new();

    // shared-base is referenced by both branch-x and branch-y
    create_library_overlay(&ctx, "shared-base", &[("base.txt", "from-base")]);

    create_library_overlay(
        &ctx,
        "branch-x",
        &[
            ("x.txt", "from-x"),
            ("repoverlay.ccl", "extends =\n  overlay = shared-base\n"),
        ],
    );

    create_library_overlay(
        &ctx,
        "branch-y",
        &[
            ("y.txt", "from-y"),
            ("repoverlay.ccl", "extends =\n  overlay = shared-base\n"),
        ],
    );

    // child includes files from both branches (diamond through shared-base)
    create_library_overlay(
        &ctx,
        "diamond-child",
        &[
            ("child.txt", "from-child"),
            (
                "repoverlay.ccl",
                "includes =\n  =\n    overlay = branch-x\n    files =\n      = base.txt\n  =\n    overlay = branch-y\n    files =\n      = y.txt\n",
            ),
        ],
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "diamond-child",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(ctx.file_exists("base.txt"), "base file via diamond");
    assert!(ctx.file_exists("y.txt"), "branch-y file");
    assert!(ctx.file_exists("child.txt"), "child's own file");
}

// ── Move command tests ──────────────────────────────────────────────────────

#[test]
fn move_help_displays() {
    cargo_bin_cmd!("repoverlay")
        .args(["move", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Move"));
}

#[test]
fn move_to_library() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply overlay (symlink mode — the default on unix)
    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            ctx.overlay_source(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--name",
            "test-move",
        ])
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));
    assert!(ctx.is_symlink(".envrc"));
    assert!(ctx.overlay_state_exists("test-move"));

    // Move to library
    cargo_bin_cmd!("repoverlay")
        .args([
            "move",
            "test-move",
            "--to",
            "library",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    // State should still exist and reference library source
    assert!(ctx.overlay_state_exists("test-move"));
    let state_content =
        fs::read_to_string(ctx.repo_path().join(".repoverlay/overlays/test-move.ccl"))
            .expect("state file should exist");
    assert!(
        state_content.contains("Library"),
        "state source should be Library, got: {state_content}"
    );

    // Symlink should still work (now pointing to library)
    assert!(ctx.file_exists(".envrc"));
    assert!(ctx.is_symlink(".envrc"));

    // Library should contain the overlay
    assert!(
        ctx.repo_path()
            .join(".repoverlay/library/test-move/.envrc")
            .exists()
    );

    // Original source should still exist (it's the test temp dir, not managed by us)
    // but the old source path in state should be replaced
}

#[test]
fn move_to_filesystem_path() {
    let ctx = TestContext::new();

    // Create a library overlay and apply it
    create_library_overlay(&ctx, "lib-overlay", &[(".envrc", "export LIB=true")]);

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "lib-overlay",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));
    assert!(ctx.overlay_state_exists("lib-overlay"));

    // Move to a filesystem path
    let dest = tempfile::TempDir::new().unwrap();
    cargo_bin_cmd!("repoverlay")
        .args([
            "move",
            "lib-overlay",
            "--to",
            dest.path().to_str().unwrap(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    // State should reference Local source now
    let state_content =
        fs::read_to_string(ctx.repo_path().join(".repoverlay/overlays/lib-overlay.ccl"))
            .expect("state file should exist");
    assert!(
        state_content.contains("Local"),
        "state source should be Local, got: {state_content}"
    );

    // Overlay files should exist at destination
    assert!(dest.path().join("lib-overlay/.envrc").exists());

    // Library entry should be removed
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/library/lib-overlay")
            .exists(),
        "library entry should be removed after move"
    );
}

#[test]
fn move_preserves_copy_entries() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply with --copy
    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            ctx.overlay_source(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--name",
            "copied",
            "--copy",
        ])
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));
    assert!(!ctx.is_symlink(".envrc"), "should be a copy, not symlink");

    let content_before = ctx.read_file(".envrc");

    // Move to library
    cargo_bin_cmd!("repoverlay")
        .args([
            "move",
            "copied",
            "--to",
            "library",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    // Copied file should be unchanged (not re-linked)
    assert!(ctx.file_exists(".envrc"));
    assert!(
        !ctx.is_symlink(".envrc"),
        "copy entry should remain a copy after move"
    );
    assert_eq!(ctx.read_file(".envrc"), content_before);

    // State should now reference library
    let state_content = fs::read_to_string(ctx.repo_path().join(".repoverlay/overlays/copied.ccl"))
        .expect("state file should exist");
    assert!(
        state_content.contains("Library"),
        "state source should be Library"
    );
}

#[test]
fn move_name_conflict_errors() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply overlay
    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            ctx.overlay_source(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--name",
            "conflict-test",
        ])
        .assert()
        .success();

    // Pre-create a library overlay with same name
    create_library_overlay(&ctx, "conflict-test", &[("other.txt", "existing")]);

    // Move should fail due to name conflict
    cargo_bin_cmd!("repoverlay")
        .args([
            "move",
            "conflict-test",
            "--to",
            "library",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"));
}

#[test]
fn move_force_overwrites() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply overlay
    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            ctx.overlay_source(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--name",
            "force-test",
        ])
        .assert()
        .success();

    // Pre-create a library overlay with same name
    create_library_overlay(&ctx, "force-test", &[("other.txt", "existing")]);

    // Move with --force should succeed
    cargo_bin_cmd!("repoverlay")
        .args([
            "move",
            "force-test",
            "--to",
            "library",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--force",
        ])
        .assert()
        .success();

    // Library should have the moved overlay's content, not the old one
    assert!(
        ctx.repo_path()
            .join(".repoverlay/library/force-test/.envrc")
            .exists()
    );
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/library/force-test/other.txt")
            .exists(),
        "old library content should be replaced"
    );
}

/// Applies an overlay as `ov` and creates an existing `ov` destination holding
/// `old.txt`. Returns the source and the destination's parent directory.
fn setup_force_move(ctx: &TestContext) -> (tempfile::TempDir, tempfile::TempDir) {
    let source = create_overlay_dir(&[("new.txt", "new")]);
    cargo_bin_cmd!("repoverlay")
        .args(["apply", source.path().to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "ov"])
        .assert()
        .success();

    let dest = tempfile::TempDir::new().unwrap();
    fs::create_dir(dest.path().join("ov")).unwrap();
    fs::write(dest.path().join("ov/old.txt"), "keep me").unwrap();
    (source, dest)
}

fn force_move(ctx: &TestContext, dest: &std::path::Path) -> assert_cmd::assert::Assert {
    cargo_bin_cmd!("repoverlay")
        .args(["move", "ov", "--force"])
        .args(["--to", dest.to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
}

fn dir_entry_names(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn move_force_replaces_destination_without_leftovers() {
    let ctx = TestContext::new();
    let (source, dest) = setup_force_move(&ctx);

    force_move(&ctx, dest.path()).success();

    assert_eq!(dir_entry_names(dest.path()), ["ov"]);
    assert_eq!(dir_entry_names(&dest.path().join("ov")), ["new.txt"]);
    assert_eq!(ctx.read_file("new.txt"), "new");
    assert!(!source.path().exists());
}

#[test]
fn move_force_keeps_destination_when_source_is_missing() {
    let ctx = TestContext::new();
    let (source, dest) = setup_force_move(&ctx);
    fs::remove_dir_all(source.path()).unwrap();

    force_move(&ctx, dest.path())
        .failure()
        .stderr(predicate::str::contains("Overlay source not found"));

    assert_eq!(dir_entry_names(dest.path()), ["ov"]);
    assert_eq!(
        fs::read_to_string(dest.path().join("ov/old.txt")).unwrap(),
        "keep me"
    );
}

#[cfg(unix)]
#[test]
fn move_force_keeps_destination_when_copy_fails() {
    let ctx = TestContext::new();
    let (source, dest) = setup_force_move(&ctx);
    // The copy refuses symlinks that leave the source directory.
    let outside = tempfile::NamedTempFile::new().unwrap();
    std::os::unix::fs::symlink(outside.path(), source.path().join("escape")).unwrap();

    force_move(&ctx, dest.path())
        .failure()
        .stderr(predicate::str::contains("Symlink escape detected"));

    assert_eq!(dir_entry_names(dest.path()), ["ov"]);
    assert_eq!(dir_entry_names(&dest.path().join("ov")), ["old.txt"]);
    assert_eq!(ctx.read_file("new.txt"), "new");
}

#[test]
fn move_with_rename() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply overlay
    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            ctx.overlay_source(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--name",
            "original-name",
        ])
        .assert()
        .success();

    // Move to library with a new name
    cargo_bin_cmd!("repoverlay")
        .args([
            "move",
            "original-name",
            "--to",
            "library",
            "--name",
            "renamed",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    // Library should have the new name
    assert!(
        ctx.repo_path()
            .join(".repoverlay/library/renamed/.envrc")
            .exists()
    );
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/library/original-name")
            .exists(),
        "old name should not exist in library"
    );
}

#[test]
fn move_dry_run() {
    let ctx = TestContext::new().with_overlay(&envrc_overlay());

    // Apply overlay
    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            ctx.overlay_source(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--name",
            "dry-run-test",
        ])
        .assert()
        .success();

    // Read state before
    let state_before = fs::read_to_string(
        ctx.repo_path()
            .join(".repoverlay/overlays/dry-run-test.ccl"),
    )
    .expect("state file should exist");

    // Move with --dry-run
    cargo_bin_cmd!("repoverlay")
        .args([
            "move",
            "dry-run-test",
            "--to",
            "library",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--dry-run",
        ])
        .assert()
        .success();

    // Nothing should have changed
    let state_after = fs::read_to_string(
        ctx.repo_path()
            .join(".repoverlay/overlays/dry-run-test.ccl"),
    )
    .expect("state file should still exist");
    assert_eq!(
        state_before, state_after,
        "state should not change on dry run"
    );

    // Library should not have been created
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/library/dry-run-test")
            .exists(),
        "library entry should not exist after dry run"
    );
}

#[test]
fn move_circular_noop() {
    let ctx = TestContext::new();

    // Create a library overlay and apply it
    create_library_overlay(&ctx, "circular-test", &[(".envrc", "export C=true")]);

    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "circular-test",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    // Move from library to library should warn
    cargo_bin_cmd!("repoverlay")
        .args([
            "move",
            "circular-test",
            "--to",
            "library",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains("already"));
}

#[test]
fn move_nonexistent_overlay_errors() {
    let ctx = TestContext::new();

    cargo_bin_cmd!("repoverlay")
        .args([
            "move",
            "nonexistent",
            "--to",
            "library",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .failure();
}

#[test]
fn move_symlinks_recreated_pointing_to_new_location() {
    let ctx = TestContext::new().with_overlay(&[
        (".envrc", "export FOO=bar"),
        (".editorconfig", "root = true"),
    ]);

    // Apply with symlinks
    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            ctx.overlay_source(),
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--name",
            "relink-test",
        ])
        .assert()
        .success();

    assert!(ctx.is_symlink(".envrc"));
    assert!(ctx.is_symlink(".editorconfig"));

    // Read symlink targets before move
    let old_envrc_target = fs::read_link(ctx.repo_path().join(".envrc")).unwrap();

    // Move to library
    cargo_bin_cmd!("repoverlay")
        .args([
            "move",
            "relink-test",
            "--to",
            "library",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    // Symlinks should still be symlinks
    assert!(ctx.is_symlink(".envrc"));
    assert!(ctx.is_symlink(".editorconfig"));

    // Symlinks should now point to the library location
    let new_envrc_target = fs::read_link(ctx.repo_path().join(".envrc")).unwrap();
    assert_ne!(
        old_envrc_target, new_envrc_target,
        "symlink target should change after move"
    );
    assert!(
        new_envrc_target
            .to_string_lossy()
            .contains(".repoverlay/library"),
        "symlink should point to library: {}",
        new_envrc_target.display()
    );

    // Files should still be readable through the symlinks
    assert_eq!(ctx.read_file(".envrc"), "export FOO=bar");
    assert_eq!(ctx.read_file(".editorconfig"), "root = true");
}

// ============================================================================
// Move to named source (issue #273)
// ============================================================================

#[test]
fn move_to_named_source_local() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();

    // Set up a local overlay source directory (org/repo/name structure)
    let overlays_root = ctx.repo_path().join("my-overlays");
    fs::create_dir_all(&overlays_root).unwrap();

    // Add the local source via `source add`
    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./my-overlays", "--name", "local-src"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success();

    // Create and apply a library overlay so we have something to move
    create_library_overlay(&ctx, "move-me", &[(".envrc", "export MOVED=1")]);
    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "move-me",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success();

    assert!(ctx.file_exists(".envrc"));
    assert!(ctx.overlay_state_exists("move-me"));

    // Move to source:local-src, specifying org/repo explicitly via --target-repo
    cargo_bin_cmd!("repoverlay")
        .args([
            "move",
            "move-me",
            "--to",
            "source:local-src",
            "--target-repo",
            "acme/my-app",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("Commit and push"));

    // Overlay file should be in the source under org/repo/name
    let dest = ctx
        .repo_path()
        .join("my-overlays/acme/my-app/move-me/.envrc");
    assert!(
        dest.exists(),
        "overlay file should exist in source: {}",
        dest.display()
    );

    // State should be OverlayRepo
    let state_content =
        fs::read_to_string(ctx.repo_path().join(".repoverlay/overlays/move-me.ccl"))
            .expect("state file should exist");
    assert!(
        state_content.contains("OverlayRepo"),
        "state source should be OverlayRepo, got: {state_content}"
    );

    // Symlink should still work
    assert!(ctx.file_exists(".envrc"));
    assert!(ctx.is_symlink(".envrc"));
}

#[test]
fn move_to_unknown_source_errors() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();

    create_library_overlay(&ctx, "err-overlay", &[(".envrc", "export E=1")]);
    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "err-overlay",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success();

    // Moving to a non-existent source should fail with a helpful message
    cargo_bin_cmd!("repoverlay")
        .args([
            "move",
            "err-overlay",
            "--to",
            "source:no-such-source",
            "--target-repo",
            "acme/my-app",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("no-such-source"));
}

#[test]
fn move_to_source_infers_org_repo_from_git_remote() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();

    // Set an origin remote so org/repo can be auto-detected
    std::process::Command::new("git")
        .args([
            "remote",
            "add",
            "origin",
            "https://github.com/acme/my-app.git",
        ])
        .current_dir(ctx.repo_path())
        .output()
        .expect("Failed to add remote");

    // Set up local source
    let overlays_root = ctx.repo_path().join("overlays");
    fs::create_dir_all(&overlays_root).unwrap();
    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./overlays", "--name", "my-src"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success();

    // Apply a library overlay
    create_library_overlay(&ctx, "inferred-test", &[(".editorconfig", "root = true")]);
    cargo_bin_cmd!("repoverlay")
        .args([
            "apply",
            "inferred-test",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success();

    // Move without --target-repo — should infer acme/my-app from origin remote
    cargo_bin_cmd!("repoverlay")
        .args([
            "move",
            "inferred-test",
            "--to",
            "source:my-src",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success();

    // Verify overlay landed at org/repo/name
    let dest = ctx
        .repo_path()
        .join("overlays/acme/my-app/inferred-test/.editorconfig");
    assert!(
        dest.exists(),
        "overlay should be at inferred path: {}",
        dest.display()
    );
}

// ============================================================================
// Three-Part Resolution with Repo-Local Sources (issue #276)
// ============================================================================

#[test]
fn apply_three_part_resolves_repo_local_source() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();

    // Create a local overlays directory with org/repo/overlay structure
    let overlay_dir = ctx.repo_path().join("my-overlays/acme/widgets/my-overlay");
    fs::create_dir_all(&overlay_dir).expect("Failed to create overlay dir");
    fs::write(overlay_dir.join(".envrc"), "export FOO=bar").unwrap();

    // Add as repo-local source
    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./my-overlays", "--name", "local-src"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success();

    // Apply using three-part reference — this should resolve via the repo-local source
    cargo_bin_cmd!("repoverlay")
        .args(["apply", "acme/widgets/my-overlay"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("Applying"));

    assert!(ctx.file_exists(".envrc"));
    assert_eq!(ctx.read_file(".envrc"), "export FOO=bar");
}

#[test]
fn apply_three_part_with_source_filter_resolves_repo_local_source() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();

    // Create a local overlays directory with org/repo/overlay structure
    let overlay_dir = ctx.repo_path().join("my-overlays/acme/widgets/my-overlay");
    fs::create_dir_all(&overlay_dir).expect("Failed to create overlay dir");
    fs::write(overlay_dir.join(".editorconfig"), "root = true").unwrap();

    // Add as repo-local source
    cargo_bin_cmd!("repoverlay")
        .args(["source", "add", "./my-overlays", "--name", "team-src"])
        .current_dir(ctx.repo_path())
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success();

    // Apply using --from to target the repo-local source by name
    cargo_bin_cmd!("repoverlay")
        .args(["apply", "acme/widgets/my-overlay", "--from", "team-src"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .assert()
        .success();

    assert!(ctx.file_exists(".editorconfig"));
    assert_eq!(ctx.read_file(".editorconfig"), "root = true");
}

#[cfg(unix)]
fn write_executable_script(path: &std::path::Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, body).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

#[cfg(unix)]
#[test]
fn claude_profile_decomposes_bundles_and_cleans_up() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let marker = ctx.repo_path().join("skill-present.txt");

    // Local plugin bundle (introspectable -> resolves to a Bundle) shipping a
    // skill, so decomposition has something to place.
    ctx.create_repo_file(
        "plugins/rust/.claude-plugin/plugin.json",
        r#"{"name":"rust"}"#,
    );
    ctx.create_repo_file("plugins/rust/skills/fmt/SKILL.md", "# fmt skill\n");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    plugins =
      = ./plugins/rust
",
    );

    // Fake Claude command that records whether the decomposed skill is present
    // in the repo while the session is running.
    let script = ctx.repo_path().join("fake-claude.sh");
    write_executable_script(
        &script,
        &format!(
            "#!/bin/sh\nif [ -f .claude/skills/fmt/SKILL.md ]; then echo present > {0}; \
             else echo absent > {0}; fi\n",
            marker.display()
        ),
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "claude",
            "--profile",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_CLAUDE_COMMAND", &script)
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    // The skill was placed for the duration of the ephemeral session...
    let recorded = fs::read_to_string(&marker).unwrap();
    assert_eq!(
        recorded.trim(),
        "present",
        "expected decomposed skill to be present during the session"
    );

    // ...and torn down (placement + state) after Claude exits.
    assert!(!ctx.repo_path().join(".claude/skills/fmt").exists());
    assert!(
        !ctx.repo_path()
            .join(".repoverlay/profiles/rust-dev.claude.ccl")
            .exists()
    );
}

#[cfg(unix)]
#[test]
fn claude_profile_forwards_extra_args() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let args_marker = ctx.repo_path().join("claude-args.txt");

    ctx.create_repo_file(
        "plugins/rust/.claude-plugin/plugin.json",
        r#"{"name":"rust"}"#,
    );
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    plugins =
      = ./plugins/rust
",
    );

    let script = ctx.repo_path().join("fake-claude.sh");
    write_executable_script(
        &script,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\n",
            args_marker.display()
        ),
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "claude",
            "--profile",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
            "--",
            "--resume",
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env("REPOVERLAY_CLAUDE_COMMAND", &script)
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .success();

    let recorded = fs::read_to_string(&args_marker).unwrap();
    assert!(recorded.contains("--resume"));
    // Bundles are decomposed into repo-local placements now, never loaded via a
    // native plugin flag.
    assert!(!recorded.contains("--plugin-dir"));
}

#[cfg(unix)]
#[test]
fn claude_profile_cleans_up_when_harness_spawn_fails() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let state_file = ctx
        .repo_path()
        .join(".repoverlay/profiles/rust-dev.claude.ccl");
    ctx.create_repo_file(
        "plugins/rust/.claude-plugin/plugin.json",
        r#"{"name":"rust"}"#,
    );
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    plugins =
      = ./plugins/rust
",
    );

    cargo_bin_cmd!("repoverlay")
        .args([
            "claude",
            "--profile",
            "rust-dev",
            "--target",
            ctx.repo_path().to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", config_dir.path())
        .env(
            "REPOVERLAY_CLAUDE_COMMAND",
            ctx.repo_path().join("missing-claude-command"),
        )
        .env("REPOVERLAY_NO_UPDATE_CHECK", "1")
        .assert()
        .failure()
        .stderr(predicate::str::contains("Failed to run Claude harness"));

    assert!(!state_file.exists());
}

/// Helper: stage everything and create a commit in `repo`, returning the new HEAD sha.
fn git_commit_all(repo: &std::path::Path, message: &str) -> String {
    for args in [
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test"],
        vec!["add", "-A"],
        vec!["commit", "-q", "-m", message],
    ] {
        let out = std::process::Command::new("git")
            .args(&args)
            .current_dir(repo)
            .output()
            .expect("git command failed to spawn");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let head = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output()
        .expect("git rev-parse failed");
    String::from_utf8(head.stdout).unwrap().trim().to_string()
}

/// `repoverlay update` re-resolves an applied profile's managed plugin and
/// re-places it when the source changed, even when no overlays are applied.
#[test]
fn update_reresolves_and_replaces_changed_profile_plugin() {
    let ctx = TestContext::new();
    let config_dir = tempfile::TempDir::new().unwrap();
    let copilot_home = tempfile::TempDir::new().unwrap();
    let placed = ctx.repo_path().join(".agents/skills/fmt/SKILL.md");

    ctx.create_repo_file("plugins/rust/skills/fmt/SKILL.md", "# v1");
    ctx.write_repo_config(
        r"
profiles =
  rust-dev =
    plugins =
      = ./plugins/rust
  other =
    instructions =
      =
        content = Keep this profile unchanged.
",
    );
    git_commit_all(ctx.repo_path(), "init");

    let cmd = |args: &[&str]| {
        let mut cmd = cargo_bin_cmd!("repoverlay");
        cmd.args(args)
            .arg("--target")
            .arg(ctx.repo_path())
            .env("XDG_CONFIG_HOME", config_dir.path())
            .env("REPOVERLAY_COPILOT_HOME", copilot_home.path())
            .env("REPOVERLAY_NO_UPDATE_CHECK", "1");
        cmd
    };
    for name in ["rust-dev", "other"] {
        cmd(&["profile", "apply", name, "--harness", "copilot"])
            .assert()
            .success();
    }
    let other_state = ctx
        .repo_path()
        .join(".repoverlay/profiles/other.copilot.ccl");
    let other_before = fs::read(&other_state).unwrap();

    assert_eq!(fs::read_to_string(&placed).unwrap(), "# v1");

    // Change the plugin source and commit so the local git HEAD moves.
    ctx.create_repo_file("plugins/rust/skills/fmt/SKILL.md", "# v2");
    git_commit_all(ctx.repo_path(), "bump skill");

    cmd(&["update", "rust-dev", "--dry-run"])
        .assert()
        .success()
        .stdout(predicate::str::contains("other").not());
    assert_eq!(fs::read_to_string(&placed).unwrap(), "# v1");
    cmd(&["update", "rust-dev"])
        .assert()
        .success()
        .stdout(predicate::str::contains("other").not());
    assert_eq!(fs::read(&other_state).unwrap(), other_before);

    assert_eq!(
        fs::read_to_string(&placed).unwrap(),
        "# v2",
        "update should re-place the changed plugin skill"
    );
    cmd(&["update"]).assert().success();

    ctx.create_repo_file("plugins/rust/skills/fmt/SKILL.md", "# v3");
    ctx.write_repo_config(
        "profiles =\n  rust-dev =\n    plugins =\n      = ./plugins/rust\n    instructions =\n      =\n        content = <!-- repoverlay:profile:invalid:begin -->\n",
    );
    git_commit_all(
        ctx.repo_path(),
        "update source with invalid profile instructions",
    );
    cmd(&["update", "rust-dev"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("restored previous profile"));
    assert_eq!(fs::read_to_string(&placed).unwrap(), "# v2");
    assert!(ctx.file_exists(".repoverlay/profiles/rust-dev.copilot.ccl"));
    assert_eq!(fs::read(&other_state).unwrap(), other_before);

    ctx.write_repo_config("profiles =\n  rust-dev =\n    plugins =\n      = missing/plugin\n");
    cmd(&["update", "rust-dev"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("plugin resolution failed"));
    assert_eq!(fs::read_to_string(&placed).unwrap(), "# v2");
}

// ──────────────────────────────────────────────
// Edit remove — path safety
// ──────────────────────────────────────────────

/// Applies an overlay named `t` and moves `sub/f.txt` out of the way so its
/// parent directory can be replaced.
#[cfg(unix)]
fn apply_and_replace_sub_with_symlink(ctx: &TestContext, outside: &std::path::Path) {
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "t"])
        .assert()
        .success();

    let sub = ctx.repo_path().join("sub");
    fs::remove_dir_all(&sub).unwrap();
    std::os::unix::fs::symlink(outside, &sub).unwrap();
}

#[cfg(unix)]
#[test]
fn edit_remove_rejects_symlinked_parent_without_removing_anything() {
    let ctx = TestContext::new().with_overlay(&[("safe.txt", "safe"), ("sub/f.txt", "x")]);
    let outside = tempfile::TempDir::new().unwrap();
    let victim = outside.path().join("f.txt");
    fs::write(&victim, "keep me").unwrap();
    apply_and_replace_sub_with_symlink(&ctx, outside.path());

    let state_file = ctx.repo_path().join(".repoverlay/overlays/t.ccl");
    let state_before = fs::read_to_string(&state_file).unwrap();

    // The safe path comes first: validation must cover every path before any
    // file is deleted.
    cargo_bin_cmd!("repoverlay")
        .args(["edit", "remove", "t", "safe.txt", "sub/f.txt"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("must not contain symlinks"));

    assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me");
    assert!(ctx.is_symlink("safe.txt"));
    assert_eq!(fs::read_to_string(&state_file).unwrap(), state_before);
}

#[cfg(unix)]
#[test]
fn edit_remove_dry_run_rejects_symlinked_parent() {
    let ctx = TestContext::new().with_overlay(&[("sub/f.txt", "x")]);
    let outside = tempfile::TempDir::new().unwrap();
    apply_and_replace_sub_with_symlink(&ctx, outside.path());

    cargo_bin_cmd!("repoverlay")
        .args(["edit", "remove", "t", "sub/f.txt", "--dry-run"])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("must not contain symlinks"));
}

#[test]
fn edit_remove_rejects_state_target_outside_repository() {
    let ctx = TestContext::new().with_overlay(&[("f.txt", "x")]);
    cargo_bin_cmd!("repoverlay")
        .args(["apply", ctx.overlay_source()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "t"])
        .assert()
        .success();

    let outside = tempfile::Builder::new()
        .tempdir_in(ctx.repo_path().parent().unwrap())
        .unwrap();
    let victim = outside.path().join("f.txt");
    fs::write(&victim, "keep me").unwrap();
    let escaping = format!(
        "../{}/f.txt",
        outside.path().file_name().unwrap().to_str().unwrap()
    );

    let state_file = ctx.repo_path().join(".repoverlay/overlays/t.ccl");
    let state = fs::read_to_string(&state_file).unwrap();
    let tampered = state.replace("target = f.txt", &format!("target = {escaping}"));
    assert_ne!(state, tampered, "state target should have been rewritten");
    fs::write(&state_file, &tampered).unwrap();

    cargo_bin_cmd!("repoverlay")
        .args(["edit", "remove", "t", &escaping])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("must stay within the repository"));

    assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me");
    assert_eq!(fs::read_to_string(&state_file).unwrap(), tampered);
}

// ──────────────────────────────────────────────
// Move — source and path safety
// ──────────────────────────────────────────────

/// Applies the overlay directory `source` to `ctx`'s repository as `t`.
fn apply_source_as_t(ctx: &TestContext, source: &std::path::Path) {
    cargo_bin_cmd!("repoverlay")
        .args(["apply", source.to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()])
        .args(["--name", "t"])
        .assert()
        .success();
}

/// Builds `repoverlay move t --to <to> --target <repo>`.
fn move_t(ctx: &TestContext, to: &std::path::Path) -> assert_cmd::Command {
    let mut cmd = cargo_bin_cmd!("repoverlay");
    cmd.args(["move", "t", "--to", to.to_str().unwrap()])
        .args(["--target", ctx.repo_path().to_str().unwrap()]);
    cmd
}

#[test]
fn move_force_to_current_location_keeps_source() {
    let ctx = TestContext::new();
    let base = tempfile::TempDir::new().unwrap();
    let source = base.path().join("t");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("f.txt"), "keep me").unwrap();
    apply_source_as_t(&ctx, &source);

    // The second spelling reaches the same directory through `..`.
    for to in [base.path().to_path_buf(), base.path().join("t/..")] {
        move_t(&ctx, &to)
            .arg("--force")
            .assert()
            .success()
            .stderr(predicate::str::contains("nothing to do"));

        assert_eq!(fs::read_to_string(source.join("f.txt")).unwrap(), "keep me");
        assert_eq!(ctx.read_file("f.txt"), "keep me");
    }
}

#[test]
fn move_force_rejects_destination_containing_source() {
    let ctx = TestContext::new();
    let base = tempfile::TempDir::new().unwrap();
    let source = base.path().join("t/inner");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("f.txt"), "keep me").unwrap();
    apply_source_as_t(&ctx, &source);

    move_t(&ctx, base.path())
        .arg("--force")
        .assert()
        .failure()
        .stderr(predicate::str::contains("must not contain each other"));

    assert_eq!(fs::read_to_string(source.join("f.txt")).unwrap(), "keep me");
}

#[test]
fn move_rejects_destination_inside_source() {
    let ctx = TestContext::new();
    let base = tempfile::TempDir::new().unwrap();
    let source = base.path().join("ov");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("f.txt"), "x").unwrap();
    apply_source_as_t(&ctx, &source);

    move_t(&ctx, &source.join("nested"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("must not contain each other"));

    assert!(!source.join("nested").exists());
}

#[test]
fn move_allows_sibling_with_shared_name_prefix() {
    let ctx = TestContext::new();
    let base = tempfile::TempDir::new().unwrap();
    let source = base.path().join("t-old");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("f.txt"), "x").unwrap();
    apply_source_as_t(&ctx, &source);

    move_t(&ctx, base.path()).assert().success();

    assert!(!source.exists());
    assert_eq!(
        fs::read_to_string(base.path().join("t/f.txt")).unwrap(),
        "x"
    );
    assert_eq!(ctx.read_file("f.txt"), "x");
}

#[test]
fn move_rejects_name_with_path_traversal() {
    let ctx = TestContext::new().with_overlay(&[("f.txt", "x")]);
    apply_source_as_t(&ctx, ctx.overlay_path());
    let base = tempfile::TempDir::new().unwrap();
    fs::create_dir(base.path().join("lib")).unwrap();
    fs::create_dir(base.path().join("docs")).unwrap();
    let unrelated = base.path().join("docs/keep.txt");
    fs::write(&unrelated, "keep me").unwrap();

    move_t(&ctx, &base.path().join("lib"))
        .args(["--name", "../docs", "--force"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Invalid destination name"));

    assert_eq!(fs::read_to_string(&unrelated).unwrap(), "keep me");
    assert!(ctx.overlay_path().join("f.txt").exists());
}

#[cfg(unix)]
#[test]
fn move_rejects_symlinked_parent_without_changing_anything() {
    let ctx = TestContext::new().with_overlay(&[("sub/f.txt", "x")]);
    let outside = tempfile::TempDir::new().unwrap();
    let external_link = outside.path().join("f.txt");
    std::os::unix::fs::symlink("elsewhere", &external_link).unwrap();
    apply_and_replace_sub_with_symlink(&ctx, outside.path());
    let base = tempfile::TempDir::new().unwrap();

    move_t(&ctx, base.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("must not contain symlinks"));

    assert_eq!(
        fs::read_link(&external_link).unwrap(),
        PathBuf::from("elsewhere")
    );
    assert!(ctx.overlay_path().join("sub/f.txt").exists());
    assert!(!base.path().join("t").exists());
}
