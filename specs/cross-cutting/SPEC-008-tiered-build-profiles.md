# SPEC-008: Tiered Build Profiles (free vs paid)

**Status:** `✅` · v0.21 · 2026-12-27
**Module:** `rust-app/` (build system, CLI, UI), `Makefile`, `RELEASE_AGENTS.md`
**Dependencies:** SPEC-006 (Native Rust App), SPEC-004 (Security), SPEC-007 (Agent Distribution Guide), SPEC-018 (Paid Features Submodule)

## Intent

Allow any UI surface or functionality to be declared **free** or **paid** in a single manifest, and compile that declaration into two build profiles: a **free** profile (all free features) and a **paid** profile (all free features **plus** all paid features — the inclusive "paid ⊇ free" model). Tier assignment is a one-line manifest edit, changeable at will; a `build.rs` validator enforces the dependency rules and turns violations into hard build errors before any application code compiles. Gated functionality never disappears from the binary — it degrades gracefully — so a free build always runs and always tells the user (and the agent) exactly what the paid plan would unlock.

**Threat-model note (per SPEC-004, v0.19).** Tiers remain a *distribution* boundary, not a licensing enforcement mechanism. The boundary is now mechanical: the paid implementation lives in a private repository, so a checkout without access to the paid submodule cannot compile the paid tier at all (SPEC-018 §18.9). The protection still comes from which binary is shipped. No secret or license check is specified or permitted here.

**Tier architecture (v0.19).** Public paid cargo features are declaration-only. Paid behavior and policy live in the private `paid/` submodule and enter the public Rust application only through the runtime registration seam defined in SPEC-018 §18.3. A public checkout that cannot access the submodule still builds and tests the free tier unchanged.

## Requirements

### 8.1 Tier Manifest

A single file, `rust-app/tiers.toml`, is the source of truth for tier assignment and dependencies. Every gated feature is declared exactly once:

```toml
[features.config]
tier = "free"

[features.fetch]
tier = "free"
depends = ["config"]

[features.multi-mailbox]
tier = "paid"
depends = ["fetch"]
```

- Each entry declares a `tier` (only `"free"` or `"paid"`) and an optional `depends` list of other feature names in the same manifest.
- `Cargo.toml` gains one cargo feature per manifest entry, plus the profile meta-features (§8.2). The manifest and the `Cargo.toml` `[features]` table must stay in sync; the validator (§8.3) checks this mechanically.
- Re-marking a feature as free↔paid is a one-line edit to `tiers.toml` (plus updating whichever profile meta-feature list references it, if the validator reports the mismatch).
- For every **paid** manifest entry, the corresponding public cargo feature is a declaration-only marker. Paid policy and implementation live in the paid workspace (SPEC-018 §18.2); public code must not read the cargo feature for behavior.

### 8.2 Build Profiles

`Cargo.toml` defines exactly two profile meta-features:

```toml
[features]
profile-free = [<every free feature, listed explicitly>]
profile-paid = ["profile-free", <every paid feature>]
```

- **Inclusive semantics:** the paid profile contains the free profile (`profile-paid` implies `profile-free`). There is no paid-exclusive build. The public crate's `profile-paid` feature changes only the generated `MAIL_TIER` stamp (§8.5); public application behavior is identical under `profile-free` and `profile-paid`.
- **Fail loudly (decided, v0.1):** `cargo build` with no profile flag must **fail** rather than silently produce an ungated binary. Mechanism: with no `CARGO_FEATURE_PROFILE_*` set, a `compile_error!` fires with a message directing the developer to `make build` (which selects a profile) / `make build-free` / `make build-paid`. There is no silent default profile.
- Makefile targets: `make build-free` builds the public crate with `--no-default-features --features profile-free`; `make build-paid` delegates to the paid workspace and produces the paid entry binary (SPEC-018 §18.5). Existing targets keep working by pinning `profile-free` explicitly: `build`/`run`/`test`/`fmt`/`fmt-check`/`clippy`/`audit` are free-profile public-repo targets. The sanctioned public entry point is always the Makefile, never bare cargo. The paid workspace's Makefile is its repository-local entry point (SPEC-018 §18.6).

### 8.3 Build-Graph Validator (`build.rs`)

`rust-app/build.rs` reads `tiers.toml` and validates it against the features actually enabled for this compilation (cargo exposes them as `CARGO_FEATURE_<NAME>` env vars). Any violation **panics**, which fails the build before application code compiles, with a message naming the offending feature(s) and the violated rule. Validation is declared with `cargo::rerun-if-changed=tiers.toml` and re-runs on profile switches.

The validator enforces:

1. **Tier direction.** A `free` feature may not (transitively) depend on any `paid` feature. Since `profile-free` contains exactly the free tier, this is the only cross-tier violation possible — no reachability walk across profiles is needed. Paid features may depend on anything.
2. **Acyclicity.** The `depends` graph contains no cycles.
3. **Dangling references.** Every name in `depends` exists as a manifest entry.
4. **Cargo sync.** Every manifest entry exists as a cargo feature; every profile meta-feature lists only known features. Every **free** feature is reachable from the selected profile (paid ⊇ free). Paid features are expected to be absent from `profile-free`. The selected paid feature contributes no public behavior: it is a declaration-only marker (§8.1), and the public CLI still returns the `paid_plan_required` stub behavior (§8.4) until the paid entry binary registers policy (SPEC-018 §18.3).

Validator failures are build-time, deterministic, and must not depend on compilation order. The validator validates `rust-app/tiers.toml` only; it never parses, walks, or requires `paid/` (SPEC-018 §18.1).

### 8.4 Gated CLI Commands

A gated CLI subcommand is **always present** in both binaries (the clap surface is identical). When a free binary runs a paid command, the registered policy causes it to return the standard JSON error contract (SPEC-006 §6.4); cargo feature selection never changes this behavior (SPEC-018 §18.3):

```json
{"error": "paid_plan_required", "message": "\"<command>\" is only available in the paid plan."}
```

with a non-zero exit code. The command must not partially execute, and `--help` output is identical across binaries. UI-initiated paid actions (GUI) show an inline notice with the same wording rather than vanishing silently.

### 8.5 Profile Identity

The active profile is stamped at compile time and reported by the binary:

- `mail-assistant-pro --version` prints `mail-assistant-pro 0.3.0 (free)` / `mail-assistant-pro 0.3.0 (paid)`.
- `mail-assistant-pro status` (existing command) includes a `profile` field in its JSON payload.
- The public crate's stamp is compile-time derived from the selected public profile meta-feature. The paid entry binary links the public crate with `profile-paid` so the stamp is `paid`, while the tier's operational policy is fixed by hook registration before application dispatch (SPEC-018 §18.3). There is no runtime detection, license check, feature-based behavior switch, or user-controllable policy override.

### 8.6 Release Artifacts

`make release` assembles **both** tiers per platform:

```
release/darwin/free/   — binary (profile-free) + AGENTS.md + LICENSE (MIT)
release/darwin/paid/   — paid entry binary + AGENTS.md + EULA.md (proprietary)
```

The free tier is built by the public repository exactly as before. The paid tier is built from the private paid workspace (SPEC-018 §18.5); `_assemble_release`, signing/notarization, and zipping flows are unchanged. (Each tier folder also appears on Linux/Windows as applicable.) The shipped `AGENTS.md` (SPEC-007) is rendered with the tier substituted, so a paid-tier workspace agent learns about paid commands and vice versa. `--version` output distinguishes the two binaries (SPEC §8.5), and both use the format `mail-assistant-pro X.Y.Z (free|paid)`.

**License document (v0.20).** Each assembled tier folder also ships its governing license document: the free tier the repository's MIT `LICENSE` (public license, © Khang Dinh); the paid tier the private paid workspace's `EULA.md` — a proprietary all-rights-reserved agreement with as-is disclaimers and a liability cap at the purchase amount. The EULA is contract-only: consistent with the threat-model note above and SPEC-018, no runtime license check, activation, or enforcement is added. The paid binary links MIT-licensed public-crate material; the EULA's third-party clause keeps those licenses in force for their portions. Assembly fails loudly if the required document is missing from its source location, and the shipped `AGENTS.md` folder layout lists the tier's license document.

**Free-only release path (v0.21).** A checkout without the paid submodule must still be able to produce free-tier artifacts: `make release-free` assembles `release/<platform>/free/` and `make release-zip-free` zips it, both with zero paid requirement (SPEC-018 §18.5). `make release` / `make release-zip` keep requiring the paid workspace.

**Stale-artifact wipe (v0.21).** Every release run removes the tier output folder(s) it is about to (re)assemble before building (`release` wipes both `release/<platform>/free/` and `release/<platform>/paid/`; `release-free` wipes only the free folder). A run that fails partway — e.g. a missing paid checkout — therefore never leaves stale artifacts from an earlier release behind.

#### 8.6.1 macOS code signing & notarization

macOS Gatekeeper blocks downloaded binaries that lack a trusted signature with
"Apple could not verify …". File attributes cannot fix this — the quarantine
flag is applied by whatever downloads the file, so the only reliable remedy is
a **Developer ID signature + notarization + stapling**.

`make release` therefore signs each darwin-tier binary as part of assembly:

- If `DEVELOPER_IDENTITY` is set (e.g.
  `make release DEVELOPER_IDENTITY="Developer ID Application: Name (TEAMID)"`),
  each `release/darwin/<tier>/mail-assistant-pro` is signed with the hardened
  runtime (`--options runtime`) and a secure timestamp, then verified with
  `codesign --verify --strict`.
- If `NOTARIZE=1` is also set, the assembled tier folder is zipped, submitted
  via `xcrun notarytool submit --wait` using the notarytool keychain profile
  named by `NOTARY_PROFILE` (default `mail-assistant-pro-notary`; created once
  with `xcrun notarytool store-credentials`), and the notarization ticket is
  stapled onto the binary with `xcrun stapler staple` and validated.
  Notarization credentials are never passed on the command line or logged.
- If `DEVELOPER_IDENTITY` is unset, the release prints a loud warning that the
  artifact keeps its ad-hoc linker signature and will be blocked by Gatekeeper
  on other Macs. This is never a hard failure, so local/dev releases still
  work.
- **Unsigned artifacts carry an `-evaluation` suffix.** When
  `DEVELOPER_IDENTITY` is unset, the assembled binary is named
  `mail-assistant-pro-evaluation` (instead of `mail-assistant-pro`) in
  `release/<platform>/<tier>/`, and the rendered `AGENTS.md` references that
  name (`{{binary}}` substitution), so every command in the guide matches the
  shipped file. The suffix is a visible, unforgeable-by-accident marker that
  the artifact is an internal/evaluation build not trusted by Gatekeeper; a
  signed release keeps the plain `mail-assistant-pro` name.
- Linux/Windows artifacts are unaffected by signing, but the suffix rule
  above applies there too (naming is platform-independent).

#### 8.6.2 macOS launch wrapper (`run.command`)

The launch path must not depend on an LLM agent reading and obeying a guide,
and the end user is non-technical — they will not report a Gatekeeper block,
so the launch path must assume the worst case and handle it silently. `make
release` therefore ships a tiny shell wrapper as the standard macOS launch
entry point for **all darwin builds, signed or unsigned, both tiers**:

- The wrapper is emitted as `release/darwin/<tier>/run.command` on every
  darwin release. It is a general pre-launch hook; preparations stack on top
  of each other before the app is launched:
  0. **App-bundle GUI relocation (darwin only, GUI launches).** A GUI app
     exec'd directly from a shell that is not bound to the user's login
     session (typical for agent harnesses — not Terminal) never shows a
     window on screen: the process stays alive but renders nothing, and
     LaunchServices registration fails. The wrapper therefore maintains a
     minimal `.app` bundle next to itself
     (`<folder>/Mail Assistant Pro.app`, user-facing,
     disposable) whose `Contents/MacOS/<binary>` is a copy of the release
     binary and whose `Info.plist` declares a stable bundle identifier and
     the human-readable application name **Mail Assistant Pro** (so macOS
     never exposes the internal hidden bundle path as the app name). Every
     darwin release also ships `AppIcon.icns` in the tier folder; the
     wrapper installs it as `Contents/Resources/AppIcon.icns` and declares
     it via `CFBundleIconFile`, so the bundle carries the app icon in
     Finder/Dock. A missing icns is tolerated — the bundle then simply has
     no custom icon. The in-app window icon (`assets/icon.png`) and the
     tray/menu-bar template icon (`assets/tray-template.png`, SPEC-010)
     are unaffected by this requirement. For
     **GUI launches** (no subcommand, or `config --field`) the wrapper runs
     the bundle through `open -n`; for **CLI subcommands** it execs the
     binary directly (no GUI, no session requirement — verified noise-free).
     GUI launches via `open` are fire-and-forget: `open -W` does **not**
     propagate the app's exit code (verified), so the wrapper cannot block
     on the GUI outcome — verification of a GUI action belongs in the
     shipped guide (SPEC-007 §7.10: exit-code checks where available,
     `config get` readback as the observable success condition).
     Sandboxed shells (typical for agent harnesses) cannot reach
     LaunchServices at all: `open` then fails with a misleading
     `-10827 kLSNoExecutableErr` ("The executable is missing") even when the
     bundle is valid (reproduced both ways on the same machine). The
     wrapper detects this, retries once after `lsregister -f`, and on
     continued failure prints the two recovery paths (re-run with
     unsandboxed permissions, or user double-clicks the wrapper) and exits
     non-zero — it never loops or silently falls back to an invisible
     direct exec.
   - **Self-diagnosis.** Because a GUI app launched via `open` has no
     terminal, a crash looks like the window "exiting immediately" with no
     explanation (observed in the field). The bundle's launcher therefore
     appends every GUI launch's combined output and exit code to
     `data/gui-launch.log`, and after a successful `open` the wrapper checks
     that the app is still alive ~2s later; if it died, the wrapper prints
     the last lines of that log and exits non-zero. The bundle itself is
     rebuilt fresh on every launch (a stale bundle from an earlier release
     behaves unpredictably under `open`).
   - **Data-path pinning (v0.15).** The wrapper resolves its app data
     directory once and passes it to `open` as an explicit
     `MAIL_ASSISTANT_DATA` environment variable. The bundle launcher refuses
     to guess if that variable is missing. A GUI launch never infers
     `data/` from the nested launcher-bundle path or an assumed caller
     environment, so a stale/cached/personalized `open` context cannot
     create or read an empty launcher-local data directory while CLI
     commands see the real mailboxes. Custom callers may set
     `MAIL_ASSISTANT_DATA`; the release default remains `<app folder>/data`.
  1. **Quarantine clear** — best-effort `xattr -d com.apple.quarantine` on
     the binary (absent flag is normal and never aborts the launch).
  2. **LaunchServices noise suppression** — AppKit/GUI apps launched from a
     shell that is not bound to the user's GUI session (typical for agent
     harnesses, not for Terminal) log benign LaunchServices failures to
     stderr (`_LSModifyNotification … returned error`,
     `com.apple.hiservices-xpcservice`, `message reply handler`,
     `scheduleApplicationNotification`). The app runs correctly regardless,
     but the noise makes a successful launch look like a failure to the
     invoking agent. The wrapper filters exactly these four LaunchServices
     patterns from stderr via a line-buffered `grep -v`; **stdout and exit
     code pass through untouched, and no other stderr line is filtered** —
     in particular the app's own JSON error output (IMAP, LLM, session
     errors) must never match the filter.
- Behavior, in order: resolve the folder from the wrapper's own location
  (`$0`, so double-click from Finder and CLI invocation behave identically);
  locate the `mail-assistant-pro-evaluation` binary next to it; run
  `xattr -d com.apple.quarantine <binary>` best-effort (never fail on "No
  such xattr" — the flag is frequently absent); then `exec` the binary with
  all arguments and its exit code passed through unchanged.
- `run.command` is executable (0755) and has a `#!/bin/zsh` shebang, so
  Finder double-click opens a Terminal window running the app — the plain
  Mac user path — while agents and the CLI keep using the binary directly.
- The wrapper is the *only* place quarantine knowledge lives for evaluation
  builds; it complements (never contradicts) the agent guide, which no longer
  carries the rule (SPEC-007 §7.11).

Acceptance criteria for §8.6.1:

1. `make release` on darwin with `DEVELOPER_IDENTITY` set produces binaries
   for which `codesign -dvvv` shows a `Developer ID Application` signature
   (not `adhoc`) and `codesign --verify --strict` passes.
2. With `NOTARIZE=1`, `stapler validate` reports a valid ticket (or the
   notarization submission failed loudly with a non-zero exit).
3. Without `DEVELOPER_IDENTITY`, `make release` succeeds and prints the
   Gatekeeper warning; no credentials are ever echoed.
4. Without `DEVELOPER_IDENTITY`, the shipped binary is named
   `mail-assistant-pro-evaluation` and every executable reference in the
   rendered `AGENTS.md` (commands, paths, `{{binary}}` substitution) uses the
   suffixed name; with `DEVELOPER_IDENTITY` set, the binary keeps the plain
   `mail-assistant-pro` name and references use it. A tier folder never
   contains both names after an assembly run.
5. Every darwin release contains `release/darwin/<tier>/run.command`:
   executable, clears the quarantine flag best-effort (§8.6.2 preparation
   1), maintains the launcher `.app` bundle, routes GUI launches through
   `open -n` into the login session and CLI subcommands through a direct
   exec with arguments, stdout, and exit codes passed through — regardless
   of signing status or tier.
6. The launcher bundle's `Info.plist` identifies the application to the user
   as **Mail Assistant Pro** through `CFBundleName` and `CFBundleDisplayName`;
   the bundle directory itself uses that human name while the CLI executable
   and command names stay unchanged. The bundle additionally carries the app
   icon: `release/darwin/<tier>/AppIcon.icns` is installed as
   `Contents/Resources/AppIcon.icns` and declared via `CFBundleIconFile`
   (§8.6.2).
7. Launching through `run.command` from a non-GUI-session shell produces no
   LaunchServices noise on stderr, while the app's own stderr output
   (e.g. JSON errors from `status`) passes through unchanged.
8. A GUI launch through `run.command` from a non-GUI-session shell shows its
   window on the user's screen (verified via offscreen-adjacent capture);
   `run.command config --field <name>` shows the deep-linked single-field
   view.
9. In a shell that cannot reach LaunchServices, `run.command` GUI launches
   fail with the recovery guidance on stderr and a non-zero exit — no
   infinite retry, no misleading success.
10. A GUI launch that dies within ~2s of starting makes `run.command` print
   the tail of `data/gui-launch.log` and exit non-zero; every GUI launch
   appends its output and exit code to that log (§8.6.2).
11. A mailboxes GUI launch with an existing non-empty config never performs a
    mailbox-list read against a new empty launcher-local data directory: the
    bundle launcher receives an explicit `MAIL_ASSISTANT_DATA` value, refuses
    to launch without one, and its `gui-launch.log` records the resolved
    data path.

#### 8.6.3 Zipped distribution artifact

In addition to the assembled `release/<platform>/<tier>/` folders, `make release-zip` writes one zip archive per profile:

```
release/<binary>-<platform>-<tier>-<version>.zip   (e.g. release/mail-assistant-pro-darwin-free-0.7.0.zip)
```

- `make release-zip` depends on `make release`, so it always zips freshly built, assembled and (on darwin) signed artifacts — never a stale folder.
- Each zip contains the complete contents of its tier's `release/<platform>/<tier>/` folder (signed or `-evaluation`-suffixed binary, `AGENTS.md`, darwin `run.command`, bundled `i18n/` packs), wrapped in a single top-level folder named `<binary>/` — the zip filename already carries platform, tier and version, so the inner folder stays plain (`mail-assistant-pro/`). Extracting yields a drop-in LLM-harness workspace directory (SPEC-007) without polluting the extraction destination.
- `<version>` is read from the freshly built binary's `--version` output (the same source used for `AGENTS.md` rendering). The zip filename carries no `-evaluation` suffix; the unsigned-artifact marker (SPEC-008 §8.6.1) stays visible inside the archive via the binary name and `AGENTS.md`.
- Archives are created with `zip -r -X` on every platform: `-X` drops extended attributes so no `._*` AppleDouble sidecar entries land in the archive and the extracted content is exactly the tier folder; Unix exec bits and the Mach-O payload (including any code signature) are preserved. The xattr-preserving `ditto` zip required by notarytool (§8.6.1) is a separate, internal artifact.
- Zipping is opt-in: the semver-bump targets (`release-patch`/`release-minor`/`release-major`) keep running `make release` only.
- **No runtime data ships:** `make release` wipes any stale `data/` folder in each tier's output directory before assembly (a binary previously run from `release/<platform>/<tier>/` would otherwise leave `data/config.json` with credentials there, SPEC-004), so neither the folders nor the zips ever contain a `data/` directory. Stale runtime-generated launcher `.app` bundles (including dot-prefixed ones) are wiped the same way: `run.command` recreates them from the current binary on every GUI launch (§8.6.2), so a leftover bundle would otherwise ship an outdated binary inside the zip.

#### 8.6.4 Universal macOS binary

Darwin release binaries are **universal (fat) Mach-O** files containing both an
`aarch64-apple-darwin` and an `x86_64-apple-darwin` slice, so a single
`release/mail-assistant-pro-darwin-<tier>-<version>.zip` runs on Apple Silicon
*and* Intel Macs (Rosetta 2 translates x86_64 → arm64, never the reverse, so an
arm64-only artifact cannot run on Intel at all).

- `make release` on macOS builds each tier twice — once per arch via
  `--target aarch64-apple-darwin` and `--target x86_64-apple-darwin` — and
  merges the results with `lipo -create` into
  `rust-app/target/release/<binary>-<tier>` before assembly. Signing (§8.6.1),
  the `run.command` wrapper (§8.6.2) and the zips (§8.6.3) operate on the
  universal binary unchanged.
- The x86_64 slice is built with the rustup `stable` toolchain, whose std ships
  both macOS targets (prerequisite: `rustup target add x86_64-apple-darwin`;
  Homebrew's `rust` only installs the host-arch std). `RUSTC` is pinned to that
  toolchain's rustc so cargo cannot resolve a host rustc from `PATH`.
- Linux/Windows releases keep building for the host arch only.

### 8.7 Screenshot Layout

Snapshot storage becomes tier-scoped to keep the volume navigable as tiers × themes grow:

```
screenshots/
  free/
    light/    SPEC-NNN-<view>-<state>-light.png
    dark/     SPEC-NNN-<view>-<state>-dark.png
  paid/
    light/    SPEC-NNN-<view>-<state>-light.png
    dark/     SPEC-NNN-<view>-<state>-dark.png
```

- `make screenshots-free` regenerates the free matrix without a paid checkout; `make screenshots-paid` requires checkout and regenerates the paid matrix; `make screenshots` runs both and fails without `paid/`, because both-tier proof is required (SPEC-018 §18.5.1). A paid-tier migration must produce zero pixel differences against the existing baselines (§8.10, SPEC-018 §18.7).
- `make diff` compares `screenshots/<tier>/<theme>/` against the committed baselines in the same paths.
- Baselines follow the same layout and are committed to git.
- SPEC-006 §6.6 and the repo `AGENTS.md` snapshot rules are updated to reference this layout.

### 8.8 Initial Feature Split

All features that exist at the time of writing are declared **free**:

| Feature | Tier | Notes |
|---|---|---|
| `config` | free | Config UI + `config` CLI |
| `fetch` | free | Fetcher + `fetch`/`daemon`/`status` CLI |
| `tracker` | free | Conversation tracking + `conversations` CLI |
| `summarize` | free | Conversation summary (SPEC-005) |

The first paid feature is **`multi-mailbox`** ("support for multiple mailboxes"), declared `tier = "paid"`; it depends on `config` and `fetch`. Its public quota-enforcement spec is SPEC-009; its policy implementation lives in the paid workspace (SPEC-018 §18.10).

A temporary `paid-demo` feature/command exists as the reference implementation of §8.4 gating (accepted v0.3, 2026-12-05); remove it when `multi-mailbox` lands.

### 8.9 Gated UI Surfaces

- Public UI code is compiled once and asks the registered tier policy for a gate decision; UI rendering is never selected by `cfg!(feature = "...")` or `#[cfg(feature = "...")]` (SPEC-018 §18.3). The default policy reproduces the free UI exactly.
- A paid-only *action* reachable from free-build UI (e.g., a button in shared views) renders with a disabled state and tooltip "Only available in the paid plan" rather than being hidden, unless the feature's own spec says otherwise.
- A paid-only *view implementation* may live in the paid workspace, but its public hook contract must leave the default free application state exactly as it was in the free-only architecture. Registration (not a cargo cfg) makes the paid implementation reachable.

### 8.10 Paid Feature Submodule

The repository layout and operational flows for paid features are specified in SPEC-018. The following invariants are binding on both specifications:

1. `paid/` is a git submodule, but its checkout is optional for public contributors. Its contents never enter the public Rust source path set or the public `Cargo.toml` dependency graph. A public-only clone builds and tests the free tier without any submodule access.
2. The paid workspace has exactly two members: `mas-paid` (paid policy and feature library) and `mas-paid-bin` (paid application entry binary).
3. Public crate behavior is identical for `profile-free` and `profile-paid` compilation except for `MAIL_TIER`; every paid cargo feature is declaration-only.
4. Release artifact paths, tier folder contents, `AGENTS.md` rendering, launch wrapper, signing/notarization, zip naming, and paid screenshot baselines remain unchanged.
5. SPEC-004 data-at-rest, redaction, no-network-server, and outbound-traffic rules apply unchanged inside the paid workspace.
6. The public version-bump/delegation flow stays atomic: when paid is checked out, `_bump` also updates the paid exact-version dependency and lockfile; when it is absent, the bump skips with an explicit paid-provisioning note (SPEC-018 §18.6.6).

## Acceptance Criteria

1. `tiers.toml` is the single source of truth; `make build-free` succeeds, and a checked-out paid workspace supports `make build-paid` (§8.8, §8.10).
2. Introducing a deliberate violation — e.g. marking `config` as `paid` while `fetch` (free) depends on it — fails the build with a readable validator message naming the feature and rule, with zero compiler errors (§8.3). Cycles and dangling refs fail the same way.
3. A paid-only command invoked on a free binary prints the `paid_plan_required` JSON error with non-zero exit; `--help` output is byte-identical between the free and paid entry binaries (§8.4).
4. `--version` reports `0.3.0 (free)` on a free build and `0.3.0 (paid)` on a paid build; `status` JSON includes `profile` (§8.5).
5. `make release` produces `release/<platform>/free/` and `release/<platform>/paid/`, each with a correctly tier-substituted `AGENTS.md`, no unsubstituted `{{placeholder}}`, and its tier license document — `LICENSE` (MIT) in the free folder, `EULA.md` in the paid folder (§8.6).
6. `make screenshots` regenerates `screenshots/{free,paid}/{light,dark}/` per SPEC-008 §8.7 and SPEC-006 §6.6; `make diff` compares against baselines at the same tiered paths; the full matrix passes the existing zero-diff + user-approval gate.
7. No secrets or profile internals leak: the `paid_plan_required` message contains no feature-graph or path information (SPEC-004).
8. `make release-zip` produces `release/mail-assistant-pro-<platform>-free-<version>.zip` and `release/mail-assistant-pro-<platform>-paid-<version>.zip`; each contains its tier's assembled folder wrapped in a top-level `mail-assistant-pro/` folder whose contents are identical to `release/<platform>/<tier>/`, with no `data/` directory (§8.6.3).
9. On macOS, `file`/`lipo -archs` reports `x86_64 arm64` for every binary in `release/darwin/<tier>/`, and each tier's binary runs natively on both Apple Silicon and Intel (§8.6.4).
10. A public-only checkout (no `paid/` contents) succeeds at `make build-free`, `make test`, `make fmt-check`, `make clippy`, `make audit`, and `make all`; attempted `make build-paid` fails with a clear checkout hint instead of resolving a `paid/` path (§8.10).
11. An automated public-source boundary check proves that no public source or test file behaviorally consumes `multi-mailbox` or any other paid feature (§8.1, SPEC-018 §18.4); the only remaining allowed effect of public paid profile compilation is the generated tier stamp.
12. Migration from feature-based paid policy to hook registration leaves every existing paid-tier screenshot unchanged after `make screenshots` and `make diff` (§8.7, §8.10, SPEC-009, SPEC-018 §18.7).
13. A public-only checkout can regenerate the free screenshot matrix via `make screenshots-free`; attempted `make screenshots` fails with the paid checkout hint rather than regenerating only the free matrix (§8.7, SPEC-018 §18.5.1).
14. A checkout without `paid/` runs `make release-free` and `make release-zip-free` to completion (free tier folder + free zip), while a `make release` that fails on the paid tier leaves no stale `release/<platform>/paid/` artifacts (§8.6, SPEC-018 §18.5).

## Changelog

### v0.21 (2026-12-27)

- Added free-only release path (`release-free`, `release-zip-free`) and stale tier-folder wipe at release start (§8.6).

### v0.20 (2026-12-27)

- Assembled tier folders now ship their governing license document: repo MIT `LICENSE` for the free tier, private-workspace `EULA.md` (proprietary, all rights reserved, contract-only) for the paid tier; assembly fails if the document is missing (§8.6, Acceptance Criterion 5).
- The shipped `AGENTS.md` folder layout lists the tier license document via a `{{license_line}}` render step (`RELEASE_AGENTS.md` module).

### v0.19 (2026-12-27)

- Rewrote the paid tier as a private `paid/` submodule with dependency inversion (Intent, §8.10, SPEC-018 §18.1–§18.2).
- Redefined paid cargo features as declaration-only markers and banned public behavioral feature cfgs (§8.1, §8.2, §8.9).
- Adjusted `build.rs` sync semantics and made public free-profile targets self-contained (§8.3).
- Replaced feature-based `build-paid` and dual-profile clippy with free-only public targets plus paid-workspace delegation (§8.2, §8.10, SPEC-018 §18.5–§18.6).
- Preserved release, signing, wrapper, zip, and screenshot/artifact contracts while paid binaries come from `mas-paid-bin` (§8.6, §8.7).
- Replaced feature-cfg UI gating with registration-driven tier policy and kept free behavior as the zero-hook default (§8.4, §8.5, §8.9).
- Added acceptance criteria for public-only builds, declaration-only features, and zero paid-screenshot diffs during migration (Acceptance Criteria).
- Added split screenshot targets, atomic public-version bump updates for the paid pin, root-AGENTS migration ownership, and public-test migration responsibilities (§8.7, §8.10, SPEC-018 §18.5, §18.6, §18.8, §18.10).
