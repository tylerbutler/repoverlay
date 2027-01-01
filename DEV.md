# Development Guide

## Prerequisites

- **Rust** 1.96+ (2024 edition) - https://rustup.rs/. Rustup uses the pinned
  development toolchain from `rust-toolchain.toml`.
- **just** - Task runner - https://github.com/casey/just
- **git** - Required at runtime for GitHub overlay functionality
- **mise** (optional) - `mise install` provisions the pinned dev tools (`cargo-cyclonedx`, `cargo-dist`, etc.) used by the supply-chain recipes - https://mise.jdx.dev/

## Building

```bash
just build      # Debug build (alias: b)
just release    # Release build (alias: r)
```

## Testing

```bash
just test           # Run all tests (alias: t)
just test-verbose   # Run tests with output shown (alias: tv)
just test <name>    # Run specific test (via cargo test)
```

Run a single test directly:
```bash
cargo test <test_name>
cargo test apply::applies_single_file  # Run specific test module::test_name
```

### Test Organization

- **`tests/cli.rs`** - CLI integration tests using `assert_cmd`
- **`tests/common/mod.rs`** - Shared test utilities and fixtures
- **`src/testutil.rs`** - Test helper module with `create_test_repo()` / `create_test_overlay()`
- **Unit tests** - Embedded within individual modules (`lib.rs`, `state.rs`, etc.)

Tests create temporary git repos using `tempfile::TempDir`. Some tests require serial execution due to environment variable handling (coverage runs use `--test-threads=1`).

## Linting and Formatting

Clippy is configured with `pedantic` and `nursery` lints enabled.

```bash
just lint       # Run clippy (alias: l)
just format     # Format code (aliases: fmt, f)
just fmt-check  # Check formatting without changes (alias: fc)
just check      # Run format check, lint, and tests (alias: c)
```

## Running Locally

```bash
just run apply ./test-overlay
just run status
just run --help
```

Or install locally:

```bash
just install    # alias: i
repoverlay --help
```

## Additional Commands

```bash
just clean          # Clean build artifacts
just watch-test     # Watch mode for tests (alias: wt)
just watch-lint     # Watch mode for clippy (alias: wl)
just test-coverage  # Run tests with coverage (alias: tc)
just coverage-html  # Generate HTML coverage report
just coverage-report # Open coverage report in browser
just audit          # Run security audit with cargo-audit and cargo-deny (alias: a)
just docs           # Build documentation (alias: d)
```

## CI

The CI workflow runs on pull requests and pushes to main:

```bash
just ci   # Runs: test, lint, fmt-check
```

## Website

Use Node.js 24 and pnpm 12.14.0 to work on the Astro/Starlight website:

```bash
cd website
pnpm install --frozen-lockfile
pnpm dev
```

Run `pnpm check:astro` to check the site and `pnpm build:site` to build it.
The build reads `Cargo.toml` for the release announcement and includes
`docs/cli-reference.md` from the repository. It does not need a Rust build.

### Cloudflare Workers Builds

Connect `tylerbutler/repoverlay` to a Worker named `repoverlay-docs` in the
Cloudflare dashboard. Configure these build settings:

| Setting | Value |
| --- | --- |
| Production branch | `main` |
| Root directory | `website` |
| Build command | Leave empty (Wrangler builds the site) |
| Deploy command | `pnpm run deploy:site` |
| Preview command | `pnpm exec wrangler preview` |
| Build variable `NODE_VERSION` | `24` |
| Build variable `PNPM_VERSION` | `12.14.0` |
| Build watch include paths | `website/*`, `Cargo.toml`, `docs/cli-reference.md` |

Enable preview builds for non-production branches. Cloudflare installs the
dependencies and provides the deployment API token; no GitHub Actions deployment
secrets are needed. Keep the full repository checkout so the build can read its
inputs outside `website/`.

`website/wrangler.jsonc` serves `dist/` as static assets, uses the site's
`404.html` for missing pages, and configures `repoverlay.tylerbutler.com` as a
custom domain. Wrangler also enables the Worker's `workers.dev` address.
Its `build.command` runs `pnpm build:site` before production and preview
deployments. The empty `previews` block enables branch previews.

Before the domain cutover, verify a Cloudflare preview while Netlify still serves
the production site. Remove the existing Netlify CNAME for
`repoverlay.tylerbutler.com` from the Cloudflare zone, then run a production build.
Cloudflare cannot create a custom domain while that CNAME exists. After you verify
the custom domain, disable Netlify builds.

To deploy from your machine, run `pnpm exec wrangler login` and
`pnpm run deploy:site` from `website/`. To check the deployment without
publishing, run `pnpm run deploy:site --dry-run`.

## Release Process

This project uses a release pipeline with clear ownership boundaries: [changie](https://changie.dev/) owns changelog content, [release-plz](https://release-plz.ieni.dev/) owns crates.io publishing and release tags, and [cargo-dist](https://rust-lang.github.io/cargo-dist/) owns binary distribution and GitHub release hosting.

### Ownership Boundaries

- **changie** (`.changes/unreleased/`, `CHANGELOG.md`) owns changelog fragments and changelog aggregation. `.changie.yaml` defines the allowed kinds/components and renders `CHANGELOG.md`.
- **release-plz** (`release-plz.toml`, `.github/workflows/release-plz.yml`) owns crates.io publishing and `v<version>` tag creation after a release PR lands on `main`. It does **not** update `CHANGELOG.md` (`changelog_update = false`) or create GitHub releases (`git_release_enable = false`).
- **cargo-dist** (`dist-workspace.toml`, `.github/workflows/release.yml`) owns binary artifacts, shell/PowerShell/Homebrew installers, GitHub release hosting, the Homebrew publish job, and SLSA build-provenance attestation of the binaries (`github-attestations = true`).
- **SBOM** (`.github/workflows/release-sbom.yml`) owns generating a CycloneDX SBOM, attaching it to the GitHub release, and creating a signed SBOM attestation bound to the released archives.
- **Custom Homebrew tap workflow** (`.github/workflows/publish-homebrew-tap.yml`) publishes the generated formula to `tylerbutler/homebrew-tap` using a GitHub App token instead of a long-lived PAT.

### Release Preflight Checklist

Before merging a release PR, ensure:

1. Local checks pass:
   ```bash
   just check      # Runs format check, lint, and tests
   ```

2. The next changelog renders correctly:
   ```bash
   just changelog-preview    # Runs: changie batch auto --dry-run
   ```

3. The release PR contains the expected release files:
   - `CHANGELOG.md` includes the aggregated changie entries.
   - Release/version files are bumped consistently, including `Cargo.toml` and `Cargo.lock`.
   - Changelog entries are complete, user-facing, and grouped under the right kind/component.

### Writing a change fragment

Write for someone who uses repoverlay but hasn't read the code. Add one fragment for each change a user would notice, not one per commit. `just change` prompts for a component, kind and body, and saves the fragment in `.changes/unreleased/`:

```yaml
component: edit
kind: Fixed
body: |-
    `edit remove` no longer panics when a path contains a backslash.
    On Unix, `sub\f.txt` now matches the managed file `sub/f.txt` unless a file with that exact name is also managed.
time: 2026-12-30T06:00:00Z
```

- **Component:** use the command name if one fits. Otherwise use `features`, `fixes`, `misc`, `library` or `apm`. `.changie.yaml` has the full list.
- **Kind:** describe the effect on users. `Breaking` and `Added` cause a minor version bump, and the other kinds cause a patch bump.
- **First line of the body:** this becomes the heading. Write a full sentence that says what changed and names the command or option. Don't repeat the kind, as in "Fixed: ...".
- **Remaining lines:** optional. Explain the impact or what the user needs to do, not how the code changed. Leave them out if the heading says enough.
- **Breaking changes:** say what users must change, with a before and after example if it helps.

The body is Markdown. Wrapped lines in a paragraph are joined, and lists keep their lines. Put code in a triple-backtick fence, because indented code without a fence is joined like a paragraph. Leave a blank line before and after lists and code blocks.

Run `just changelog-preview` to check the result.

### Release Flow

1. **Prepare changelog fragments** - User-facing changes should include a fragment created with:
   ```bash
   just change    # Runs: changie new
   ```

   See [Writing a change fragment](#writing-a-change-fragment) for what to put in it.

   No changelog fragment is needed for CI-only/release-plumbing documentation changes that do not affect the published binary.

   The `Changelog` PR check fails if any commit is a `feat`, `fix`, `refactor`, `security` or breaking change and the PR adds no fragment.

2. **Create/update the release PR** - On every push to `main`, the changie release workflow (`.github/workflows/changie-release.yml`) checks for unreleased fragments in `.changes/unreleased/`. If found, it batches them into `CHANGELOG.md`, bumps `Cargo.toml`, and creates or updates a release PR. A subsequent step in the workflow then updates `Cargo.lock` to match the new version.

3. **Merge the release PR** - After the preflight checklist passes, merge the release PR to `main`. This triggers:
   - The changie release workflow, which runs again but skips if no unreleased fragments remain.
   - The release-plz workflow (`.github/workflows/release-plz.yml`), which detects the version change in `Cargo.toml`, publishes the crate to crates.io, and creates the `v<version>` git tag configured by `release-plz.toml`.

4. **Publish binaries and installers** - The `v<version>` tag created by release-plz triggers the cargo-dist release workflow (`.github/workflows/release.yml`, via the `**[0-9]+.[0-9]+.[0-9]+*` tag pattern). It builds the configured targets (`aarch64-apple-darwin`, `x86_64-apple-darwin`, `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`), creates the GitHub release, uploads artifacts, attests SLSA build provenance for the binaries, publishes shell/PowerShell installers, and invokes the custom Homebrew publish job (`.github/workflows/publish-homebrew-tap.yml`).

5. **Generate and attest the SBOM** - Publishing the GitHub release fires the `release-sbom.yml` workflow (on `release: published`). It runs `just sbom` to produce a CycloneDX SBOM (`repoverlay.cdx.json`), uploads it as a release asset, and creates a signed SBOM attestation bound to the released archives via `actions/attest`.

### Supply Chain: SBOM and Attestations

Releases ship two kinds of [GitHub Artifact Attestations](https://docs.github.com/actions/security-guides/using-artifact-attestations-to-establish-provenance-for-builds), both signed via Sigstore:

- **Build provenance** for each binary archive, produced by cargo-dist (`github-attestations = true` in `dist-workspace.toml`, regenerated into `release.yml`).
- **SBOM attestation** binding the CycloneDX SBOM to the released archives, produced by `release-sbom.yml`.

The SBOM (`repoverlay.cdx.json`) is also attached to the GitHub release as a downloadable asset.

Local tooling (installed via `mise install`):

- `just sbom` - generate the CycloneDX SBOM locally (uses `cargo-cyclonedx`).
- `just dist-generate` / `just dist-plan` - regenerate and validate `release.yml` after editing `dist-workspace.toml` (uses the pinned `cargo-dist`).
- `just sbom-attest-verify <archive>` - verify attestations for a downloaded release archive:

```bash
gh release download v<version> --pattern 'repoverlay-*.tar.xz'
just sbom-attest-verify repoverlay-x86_64-unknown-linux-gnu.tar.xz
```

### Conventional Commit Types

release-plz follows conventional commits for release semantics:
- `fix:` - Patch version bump
- `feat:` - Minor version bump
- `feat!:` or `BREAKING CHANGE:` - Major version bump

### Required Secrets and Permissions

All release secrets are configured in GitHub Actions:

- **`CARGO_REGISTRY_TOKEN`** - crates.io API token used by release-plz to publish the crate.
- **`RELEASE_APP_ID`** - GitHub App ID used to mint installation tokens for release automation.
- **`RELEASE_APP_PRIVATE_KEY`** - GitHub App private key used with `RELEASE_APP_ID`.
- **`GITHUB_TOKEN`** - Automatically provided by GitHub Actions; cargo-dist uses it for artifact upload and GitHub release creation.

The GitHub App configured by `RELEASE_APP_ID`/`RELEASE_APP_PRIVATE_KEY` must be installed on both repositories it writes to:

- `tylerbutler/repoverlay` with contents/write access for release PR, tag, and release automation.
- `tylerbutler/homebrew-tap` with contents/write access so `.github/workflows/publish-homebrew-tap.yml` can update the Homebrew formula.

## Profiles Feature Status

*Snapshot: 2026-06-10.*

The full profiles + plugins implementation landed on `main` in #347 (squash of the `profiles` branch) and shipped hidden in **v0.15.0**. All profile-related tests pass on `main` (46 tests via `cargo test profile`). The feature is **public as of v0.17.0**: the `profile`, `claude`, and `copilot` commands appear in `--help` and the CLI reference alongside `marketplace`.

### CLI surface

| Command | Purpose |
| --- | --- |
| `repoverlay profile list/show/apply/status/remove` | Persistent profile lifecycle (`apply`/`status`/`remove` take `--harness claude\|copilot`) |
| `repoverlay claude --profile X [--profile Y] [-- args]` | Run Claude with profiles applied for the process lifetime (ephemeral) |
| `repoverlay copilot --profile X [--profile Y] [-- args]` | Same for GitHub Copilot CLI |
| `repoverlay marketplace …` | Manage the plugin marketplace registry |
| `repoverlay update` | Also re-resolves managed profile plugins (full update only, not single-overlay) |

### What a profile contains and how each part maps to a harness

A profile (`ProfileConfig` in `src/profile.rs`) is defined under the `profiles` key of the CCL config (global `~/.config/repoverlay/config.ccl` or repo-local `.repoverlay/config.ccl`) and has four fields. Per-harness placement is owned by the applicators in `src/profile_applicators/` and the `AgentHarness` enum (single source of truth for harness paths).

| Profile content | Claude mapping | Copilot mapping |
| --- | --- | --- |
| `description` | None — display-only in `profile list`/`show` | Same |
| `overlays` (list of overlay refs) | `ApplyOverlay` through the regular overlay apply machinery; harness-independent | Same |
| `instructions` (each entry exactly one of `source` file path or inline `content`) | Concatenated into a marker-delimited managed region keyed by profile name in `<repo>/CLAUDE.md`, coexisting with user content and other profiles' regions | Same, targeting `<repo>/AGENTS.md` |
| `plugins` → bundle `skills/` | Copied to `<repo>/.claude/skills/<skill>` | Copied to `<repo>/.agents/skills/<skill>` |
| `plugins` → bundle `agents/` | Copied to `<repo>/.claude/agents/<agent>` | Copied to `<repo>/.github/agents/<agent>` |
| `plugins` → bundle `.mcp.json` `mcpServers` | Merged into `<repo>/.mcp.json` under `mcpServers`, `${CLAUDE_PLUGIN_ROOT}` substituted with the cached bundle dir; RFC 6901 per-pointer ownership for conflict detection and clean removal; two plugins providing the same server is an error | Same target and semantics (Copilot CLI also keys servers under `mcpServers`) |
| `plugins` → bundle `hooks/`, `commands/` | `SkipCapability` — not decomposable | `SkipCapability` — unsupported |
| `plugins` with `install = delegate` (or managed plugins whose source cannot be cached/introspected) | `enabledPlugins` (`"name@marketplace": true`) + `extraKnownMarketplaces` merged into `.claude/settings.json` (`scope = project`, default for persistent applies) or `.claude/settings.local.json` (`scope = local`, default for ephemeral); requires the marketplace to be registered with a URL | `SkipCapability` — delegate plugins are Claude-only |

Plugin references (`PluginRef` in `src/plugin.rs`) are either marketplace refs (`marketplace/plugin` shorthand, or a table with optional `ref` pin, `install = managed|delegate`, delegate `scope`) or local paths (starting with `.` or `/`). Bundles use the Claude plugin format (`.claude-plugin/plugin.json`).

Harness identity (`AgentHarness` in `src/profile_applicators/mod.rs`): stable ids `claude`/`copilot`; config homes `~/.claude` and `~/.config/github-copilot` (overridable via `REPOVERLAY_CLAUDE_HOME` / `REPOVERLAY_COPILOT_HOME`); launch programs `claude`/`copilot` (overridable via `REPOVERLAY_*_COMMAND`); removable JSON targets are `.mcp.json` plus, for Claude, `.claude/settings.json` and `.claude/settings.local.json`.

### Lifecycle guarantees

- Everything a profile applies lands inside the target repo's working tree, git-excluded — no user- or machine-global writes.
- Persistent applies are transactional (rollback on failure) and recorded under `<repo>/.repoverlay/profiles/`; `repoverlay restore` rebuilds profiles after `git clean` via external snapshots.
- Ephemeral sessions hold PID lock files with stale-lock recovery (survives `SIGKILL`/power loss), refuse to run over an already-persistent profile, and roll back all placements when the session exits or is interrupted.
- Plugin decomposition is identical for persistent and ephemeral applies; only the delegate settings scope default differs.

### Remaining work

- **Hooks and commands**: plugin bundle `hooks/` and `commands/` are never decomposed for either harness.

The website profiles guide, homepage announcements, design specs (`docs/superpowers/specs/`), and unreleased changelog fragments were brought over from the `profiles` branch in the v0.17.0 announcement PR, with revision notes where the shipped behavior diverged from the specs. The branch's implementation plans (`docs/superpowers/plans/`) and the `Fixed` fragment for never-released behavior were intentionally not brought over; they remain in git history on the `profiles` branch.

## Vendored Agent Skills

The repository tracks skills for AI coding agents working on this codebase: `.claude/skills/` (Claude Code) and `.agents/skills/` (other harnesses) hold vendored skill copies, and `skills-lock.json` pins each skill's upstream source and version. These are contributor tooling only — they are not part of the published binary and do not appear in user documentation.

## Project Structure

See [ARCHITECTURE.md](ARCHITECTURE.md) for detailed module structure and responsibilities.
