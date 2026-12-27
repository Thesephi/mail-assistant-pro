# SPEC-018: Paid Features as a Private Submodule

**Status:** `[WIP]` · v0.2 · 2026-12-27
**Module:** `paid/`, `paid/mas-paid/`, `paid/mas-paid-bin/`, public hook seam (`rust-app/src/hooks.rs`), public Makefile targets, release assembly
**Dependencies:** SPEC-004 (Security), SPEC-006 (Native Rust App: §6.8, §6.9, §6.11, §6.12), SPEC-008 (Tiered Build Profiles), SPEC-009 (Multi-Mailbox), SPEC-012 (Generic IMAP Providers), SPEC-013 (Real-Mailbox Regression Tests)

## Intent

Move paid feature policy and implementation out of the public repository into a private git submodule mounted at `paid/`, using dependency inversion so the public crate exposes a stable registration seam while never depending on the paid workspace; a public checkout without private-repo access remains a fully usable free-tier checkout, a checked-out paid workspace compiles a paid entry binary with the same user-facing contract and artifacts, and the protection boundary remains distribution rather than license enforcement.

## Requirements

### 18.1 Repository and submodule layout

The authoritative end state is:

```text
mail-assistant-pro/                  public superproject (layout unchanged)
├── rust-app/                        public Rust crate and public specs/build rules
│   └── src/hooks.rs                 public tier-policy registration seam
├── paid/                            git submodule; private repository
│   ├── Cargo.toml                   cargo workspace with exactly two members
│   ├── Cargo.lock                   workspace lockfile; pins the linked public version
│   ├── Makefile                     repository-local SDLC entry point (§18.6)
│   ├── mas-paid/                    library crate: paid policy/feature implementations
│   └── mas-paid-bin/                binary crate: paid entry executable
├── release/                         unchanged public release output (gitignored)
└── screenshots/                     public baselines, including paid/<theme>/ (unchanged)
```

1. The public superproject declares the submodule path `paid`, intended URL `git@github.com:Thesephi/mail-assistant-pro-paid.git`, and a deterministic local branch name (`main` unless a future repository convention specifies otherwise). The placeholder URL is normative until changed by an explicit spec amendment; contributors never invent or silently change the URL.
2. The private repository may not exist yet. The migration fallback is a plain nested working copy/repo at `paid/` that is not committed into the public repository and has no public Cargo path. It must already satisfy this spec's workspace layout so promotion is mechanical. Local fallback status may be recorded in the public repository's local Git excludes, but no committed rule may make `paid/` impossible to later track as a submodule.
3. When the private remote repository exists, promotion is by normal submodule registration (for example, `git submodule add git@github.com:Thesephi/mail-assistant-pro-paid.git paid`, followed by the standard two-repository commit dance in §18.8); a contributor must never copy private sources into a public commit.
4. The public crate must never mention `paid/` in `Cargo.toml`, build metadata, source imports, module paths, error text, or dependency graph. Cargo must be able to resolve `rust-app/Cargo.toml` and `rust-app/Cargo.lock` with `paid/` absent.
5. The paid workspace contains exactly the members `mas-paid` and `mas-paid-bin`; it does not add `rust-app` as a workspace member, does not contain duplicate backend/CLI/UI code, and does not release, publish, or vendor artifacts. Build output lives in workspace-local Cargo target directories and is not committed.
6. `paid/Cargo.lock` is intentionally committed in the private repository. It records the exact public crate version and dependency graph (§18.2.2); when it changes, the two-repository dance commits it to the private repo before the public pointer update (§18.8.4–§18.8.5).

### 18.2 Paid workspace crate contracts

1. `mas-paid` is a non-published Rust library crate. It is the single home for paid feature policy and paid-feature implementations that are not already public enforcement surfaces.
2. `mas-paid` depends on the public crate by path and exact semantic version, represented as `../../rust-app` when `paid/` is mounted at the repository root. Its dependency metadata pins the current public crate version (currently `=0.12.0`), so an unintended public-version bump fails paid workspace resolution/build loudly; the paid `Cargo.lock` records that linked version.
3. `mas-paid-bin` is a non-published Rust binary crate. Its `[[bin]]` target is named exactly `mail-assistant-pro`. It links the public crate, links `mas-paid`, requests the public `profile-paid` declaration-only marker so `BUILD_TIER` is `paid`, performs hook registration once (§18.3), and then delegates all argument parsing, dispatch, GUI, screenshot, daemon, and CLI behavior to the public application entry point.
4. The paid workspace must not define a second general application, re-implement public defaults, read license inputs, inspect the private repo's remote state, or add user-controllable tier selection.
5. `mas-paid` may use public backend/UI extension points but must not mutate public data formats. Any needed hook must be added to the public seam as a forward-compatible contract; the paid workspace must not cast private state in/out of public types in a way that bypasses that contract.
6. The paid workspace uses its own lockfile and dependency versions. Direct Rust dependencies use exact versions (SPEC-004 §4.1); shared public dependencies must not be downgraded in a way that produces a graph divergent from the public build without an explicit paid-repo update.
7. Compatibility validation is deliberately lightweight: exact linked public version + paid `Cargo.lock`, Rust ownership/lifetime/type checking at the hook seam, and paid workspace tests. No version network call, license server, or runtime integrity check is permitted.

### 18.3 Public hook-seam contract

1. The public crate owns a public runtime registration seam, at minimum `rust-app/src/hooks.rs`. Its default state must reproduce today's free behavior exactly: mailbox quota `1`, `mailbox_is_gated(index) = index >= 1`, mutating mailbox commands beyond quota return `paid_plan_required` (SPEC-009 §9.2), and every gated UI notice/render remains unchanged.
2. The seam exposes a process-lifetime tier policy object or equivalent type. Its v0.1 field is `mailbox_quota`; paid registration supplies `usize::MAX`. Future fields may be added, but every default must preserve free behavior, and policy objects remain cheap, in-process, synchronous values.
3. `hooks::install_policy` (or the chosen equivalent) registers policy exactly once and fails loudly if called twice. The public free entry binary installs/free-instantiates the default before dispatch; `mas-paid-bin` calls the paid-policy registration before dispatch. If neither registration was performed, public reads return the free default.
4. `mailbox_quota()` and every existing consumer (`config::is_gated`, CLI mutation checks, `state` allow checks, fetch skipping, screenshot fixture behavior, and gated UI rendering) remain in the public crate but read the registered policy. Enforcement, error contract, and UI rendering are not moved to `mas-paid`.
5. No public source or test file may behaviorally gate on `cfg!(feature = "<paid-feature>")`, `#[cfg(feature = "<paid-feature>")]`, or an equivalent conditional compilation macro. The `profile-free`/`profile-paid` selection checks in `lib.rs`'s fail-loudly rule and the generated `MAIL_TIER` value are the only sanctioned public profile-feature dependencies. Public paid feature names are declaration-only.
6. The paid policy registration is compile-time per binary: it is a fixed call in the executable entry point, never derived at runtime from configuration, environment variables, user choice, remote policy, license data, or a secret. This is *policy registration before dispatch*, not runtime tier detection.
7. The seam does not contain paid-branding strings, private paths, URLs, feature flag identities, credentials, or a mutable global proposed by application users. It is desktop-app-internal and never exposed over a network interface.

### 18.4 Compile-time and checkout invariants

1. Public `profile-free` remains a complete free build and adds no declaration from `paid/`. `make build-free` and `make test` must succeed from a public-only clone without authenticated Git access and without any `paid/` contents.
2. Public `tier` features with `tier = "paid"` in `rust-app/tiers.toml` remain declared in public `Cargo.toml` and listed by `profile-paid` solely to satisfy SPEC-008 §8.3 rule 4. They have empty feature bodies and no public behavior.
3. A public crate compilation with `profile-free` and one with `profile-paid` must differ only in the generated `MAIL_TIER` environmental value (SPEC-008 §8.5). No corresponding Rust source feature gate may change behavior.
4. The public build validator continues to validate only `tiers.toml`; it must not read or evaluate `paid/`. The paid workspace may add its own workspace-level validation (§18.2.7 and §18.6).
5. Public lint/CI includes a mechanical declaration-only boundary check for paid features. It fails if a paid feature name appears in a public behavioral cfg or if a private path is referenced by the public source/Cargo graph.
6. `cargo build` with no public profile continues to be a developer error (SPEC-008 §8.2). Bare-cargo paid compilation is not a sanctioned public command; the official paid path is `make build-paid` from the public Makefile or the paid workspace's own Makefile.

### 18.5 Public Makefile delegation

1. The public Makefile remains the sole public SDLC entry point in accordance with SPEC-006 §6.12. The following targets have this contract:
   - `all`: free-only public CI (`fmt-check`, free-profile `clippy`, `test`, `audit`, `platform-check`); it must not delegate to the paid workspace even when `paid/` is checked out.
   - `build`, `run`, `test`, `fmt`, `fmt-check`, `clippy`, `audit`: public free-profile targets unchanged except that `clippy` deliberately removes its former paid-profile leg.
   - `build-paid`: verifies `paid/Cargo.toml` exists, prints `paid/ is not checked out — run: git submodule update --init` when missing, exits non-zero, and otherwise delegates to the paid workspace Makefile and exposes the resulting paid binary under its specified target path.
   - `screenshots`: verifies both the free binary/build path and paid workspace path exist, delegates the paid binary build, then renders the existing tier × view × state × theme matrix with the paid binary for `screenshots/paid/<theme>/`.
   - `release`: first performs the existing free build/assembly, then requires the checked-out paid workspace and delegates the paid build; `_assemble_release`, `_sign_release`, and `_zip_release` consume the canonical paid binary as the paid-tier binary.
   - `release-zip`, `zip` naming, and macOS universal/lipo orchestration retain their current artifacts and names.
   - `release-free`: assembles/refreshes `release/<platform>/free/` only; it never requires a paid checkout and succeeds with zero submodule access.
   - `release-zip-free`: zips the free tier only, with the same zero-requirement contract.
   - Stale wipe: `release` wipes both tier output folders and `release-free` wipes the free folder before assembling, so a failed run never leaves stale artifacts from an earlier release (SPEC-008 §8.6 v0.21).
   - `clean`: cleans both Cargo target trees and `release/` output, including the paid workspace's target path, and must not delete or reset `paid/`, its Git checkout, or any user data in an application `data/` directory.
2. The paid workspace's canonical debug artifact is `paid/target/debug/mail-assistant-pro`, and its canonical release artifact is `paid/target/release/mail-assistant-pro` (with Darwin target-triple intermediates as needed). Public release/screenshot targets may copy or merge that binary for race-safe/orchestration reasons, but they may not rename it during the workspace build or remove the canonical artifact from the paid target tree.
3. `screenshots-free` builds the public free binary and renders the entire existing free-tier view × state × theme matrix into `screenshots/free/<theme>/`; it has no submodule requirement.
4. `screenshots-paid` verifies `paid/Cargo.toml` exists and delegates the paid binary build, then renders the existing paid-tier matrix into `screenshots/paid/<theme>/`; without `paid/`, it fails with the exact checkout hint. Matrix contents and baseline paths remain unchanged.
5. `screenshots` runs `screenshots-free` followed by `screenshots-paid`. Because the established acceptance gate requires both tiers, it intentionally fails with the same checkout hint when `paid/` is absent rather than silently regenerating only free snapshots.
6. A missing paid checkout may fail only targets explicitly defined as paid targets: `build-paid`, `screenshots-paid`/`screenshots`, `release`, `release-zip`, and derived release operations. All other free/public targets continue to succeed without it; `release-free` and `release-zip-free` are free targets and never fail on a missing checkout.
4. Snippet/local development invocations outside these targets are not accepted as proof of a completed build.

### 18.6 Paid repository lifecycle and CI contract

1. The paid repository contains its own `Makefile` as its sole local SDLC entry point; it has no Node/npm tooling. Its minimum contract is:
   - `build`: build the paid workspace and emit `mail-assistant-pro` (paid entry binary).
   - `test`: run paid workspace tests.
   - `fmt` / `fmt-check`: format and check both paid workspace members.
   - `clippy`: run workspace-wide clippy with `-D warnings`.
   - `audit`: run Cargo audit without fetching an advisory database (`--no-fetch`), consistent with the public Makefile's current contract.
   - `all`: `fmt-check`, `clippy`, `test`, `audit`, and paid compatibility/boundary checks.
   - Paid compatibility/boundary checks must fail if the workspace member list is not exactly §18.1/§18.2, `cargo tree -p mail-assistant-pro` resolves another public crate version/path, the binary target is not `mail-assistant-pro`, the public source/Cargo graph references `paid/`, or a paid source uses an ungoverned network destination.
2. Paid CI is repository-local and independent from public `make all`. The public gate does not mark skip/pass based on private checkout presence or absence.
3. The paid Makefile must fail before app dispatch when the public version requirement cannot be resolved (§18.2.2) or when the workspace layout violates §18.1/§18.2.
4. Any paid task that touches mail setup or fetch logic must also run the applicable public real-mailbox regression suite (`rust-app/tests/regression_imap.rs`, SPEC-013) where credentials are configured. Providers without credential variables are skipped, but a skip is not treated as a pass on a machine configured for those providers.
5. A paid commit must include updated paid `Cargo.lock`; a public version bump that changes the paid link requirement is part of the paid pull/commit contract, not a silent policy override.

6. The public version-bump flow must be atomic with the paid dependency update. When `paid/` is checked out, the public `_bump` flow and any future public version-bump target update the exact public-crate dependency in `paid/mas-paid/Cargo.toml` and the paid `Cargo.lock` in the same sanctioned flow. A subsequent paid build/release must not wait for a manual, uncoordinated pin repair. When `paid/` is absent, the bump flow skips the paid update with an explicit note that paid release provisioning still requires the private workspace update/init. This applies to the existing `_bump` and release-patch/minor/major flows and any future version target.

### 18.7 Screenshots and release flows

1. Paid snapshot baselines stay in the public repository at `screenshots/paid/<theme>/` with the exact SPEC-008 §8.7 paths and names. `make diff` and user approval rules are unchanged.
2. The paid snapshot renderer is the `mas-paid-bin` output, not a public binary compiled with a paid cargo feature. Because business behavior and UI rendering remain public, migration of the existing multi-mailbox policy must produce zero pixel diffs in every existing `screenshots/paid/<theme>/` baseline; a diff is a migration bug unless the feature's own spec allocates a new state.
3. The paid tier release artifacts remain exactly: `release/<platform>/{free,paid}/`, `mail-assistant-pro`/signed name rules, rendered `AGENTS.md`, darwin `run.command` and launcher bundle behavior, darwin `AppIcon.icns`, bundled `i18n/`, and zip names from SPEC-008 §8.6.
4. Darwin paid releases remain universal binaries with both `aarch64` and `x86_64` slices. The public and paid Makefiles may divide orchestration, but the end artifact and lipo/signing/verification contract do not change from SPEC-008 §8.6.4.
5. Release assembly never ships runtime data. It retains the current `data/` wipe behavior before assembly or zipping, and the paid workspace contains no application data directory or credentials.

### 18.8 Private-submodule workflow

1. A full developer checkout uses `git clone --recursive` or a normal public clone followed by `git submodule update --init`. An SSH-provisioned contributor gets the paid workspace; a public-only contributor gets a working free checkout and can perform all free targets.
2. When a submodule checkout has no private access, public build work succeeds. The attempted update may fail with Git's authentication error, but that must not be misinterpreted as a free-tier build failure.
3. A checked-out submodule commonly enters a detached HEAD state. Before editing it, explicitly check out its intended branch (normally `main`); do not attempt to commit to the detached public checkout state.
4. Every paid feature follows the two-repository dance: commit inside `paid/` to the private repository, push there, return to the public superproject, stage the updated gitlink, and commit the public pointer with a spec-reference message. The public commit must pin an exact paid commit, never a floating ref.
5. A public commit may update the pointer only after the private repository contains the referenced commit and its CI artifacts/proofs are available under that commit's workflow.
6. A contributor without paid access may send free/public changes but cannot introduce paid behavior. To ship paid work, the contributor needs access to the separate private repository or an approved collaborator must move the paid commit there.
7. The migration implementation must update the root `AGENTS.md` in the same migration commit so the repository guide does not contradict the new tree: the project-structure section gains `paid/`, build-command documentation describes `make build-paid` delegation and `git submodule update --init`, and platform/structure notes reflect the separate public and private repositories. `RELEASE_AGENTS.md` changes only when its rendered contract changes. The binary name and tier substitutions remain unchanged, so this SPEC expects `RELEASE_AGENTS.md` to be a no-op unless a later release-detail amendment proves otherwise.

### 18.9 Security and threat model

1. The tier boundary is source availability: a checkout without access to the private paid repository cannot compile a paid binary because the implementation is not present. This is the only protection model; no license check, runtime feature unlock, anti-debugging, environment sniffing, or runtime secret detection is added.
2. The distribution-boundary rationale from SPEC-004/SPEC-008 remains unchanged: protection comes from which binary is shipped and installed, not from a check at app startup.
3. The paid workspace must not add network listeners. Its only allowed outbound traffic is the existing IMAP over TLS connection and the optional LLM endpoint over TLS; it must not add telemetry, version checks, license-server calls, update checks, or other network calls.
4. All application data remains under the public backend's app-folder `data/` directory (or the user-specified override when explicitly permitted elsewhere). No paid-side secret, token, cache, or database may be stored anywhere else.
5. SPEC-004 file modes, encryption, redaction, logging, atomic-write, path-validation, and no-plaintext-secret rules apply identically to code compiled from `mas-paid` and `mas-paid-bin`.
6. No new secrets, service accounts, license keys, private-key material, or credentials are introduced by this architecture. Git SSH keys remain standard contributor authentication and must never be embedded in repository content.

### 18.10 Multi-mailbox policy migration

1. The quota *policy* — paid registration that substitutes `usize::MAX` for the default free quota `1` — moves to `mas-paid` and is installed by the paid entry binary before app dispatch.
2. The quota *enforcement* stays public: `mailbox_quota()`/`mailbox_is_gated()` consumers, config gating, `paid_plan_required` JSON/output/exit behavior, no-partial-mutation ordering, status gating, daemon/config skipping, and every gated UI affordance remain in `rust-app` (SPEC-009 §9.1–§9.5).
3. Existing behavior, CLI JSON, success payloads, error JSON, help text, and screenshot states must remain exactly the same. SPEC-009 remains the behavioral spec; SPEC-018 only changes where the paid policy value is supplied.
4. The public `multi-mailbox` marker remains in `tiers.toml` and `Cargo.toml`, and `tiers.toml` remains the authoritative declaration that the *policy* is paid, per SPEC-008 §8.1.
5. Temporary feature-based quota/policy code is removed from the public crate during migration; the public seam's default is the only public fallback.
6. Existing public integration tests that assert both free and paid quota behavior are migrated in the same implementation commit: free-behavior assertions remain in `rust-app/tests` with the default/unregistered public policy; paid assertions (unlimited quota, ungated mutations, `gated: false` status) move to new paid-workspace integration tests (`mas-paid/tests` or `mas-paid-bin/tests`) that execute the paid entry binary. No behavioral paid-feature cfg remains anywhere in public source or tests (§18.3.5, §18.4.5).

7. `mailbox_quota()` and `mailbox_is_gated()` lose `const fn` status because they read the registered runtime seam. The implementation must audit every compile-time-constant caller—including array sizing, const initialization, type-level state, screenshot fixtures, and tests—and convert those callers to runtime values. Observed quota/gating behavior and rendering must remain unchanged.

8. Migration verification must cover a public-only free run, a checked-out paid run, the migrated free/paid test split, and the screenshot zero-diff gate described in §18.7.2.

## Acceptance Criteria

1. A fresh public-only clone (no `paid/` contents) runs `make build-free`, `make test`, `make fmt-check`, `make clippy`, `make audit`, and `make all` successfully with zero authenticated submodule operations; the resulting free binary and its `--help` output are usable.
2. A fresh public-only checkout's public `Cargo.toml` resolution and build graph never touches a path under `paid/`; `make build-paid` fails with the exact checkout hint rather than a missing-path Cargo error.
3. The paid workspace has exactly `mas-paid` and `mas-paid-bin`, the binary crate emits `mail-assistant-pro`, and `mas-paid` depends on the public crate through the `../../rust-app` path with the exact linked public version pinned.
4. Changing the public crate version without updating the paid dependency/lockfile causes the paid workspace build to fail loudly at version resolution or compilation; restoring the pinned version makes it build again.
5. `mas-paid-bin` executes the paid registration before public command dispatch; its `--version` prints `mail-assistant-pro <X.Y.Z> (paid)`, while the public free binary prints `(free)`. Neither binary performs a runtime tier check.
6. The free binary preserves the default quota of one; the paid binary allows all configured mailboxes; `mailbox list/add/edit/remove/status`, help output, UI gating, fetch skipping, and no-partial-mutation ordering match SPEC-009 §9.1–§9.5 in both binaries.
7. A public grep/lint gate reports no behavioral cfg for any paid feature in `rust-app/src` or `rust-app/tests`, and public `profile-free`/`profile-paid` compilation differs only by the tier stamp (SPEC-008 §8.5).
8. With `paid/` checked out, `make build-paid` produces the exact paid binary through the paid workspace, `make release` produces unchanged artifacts, and `make clean` removes public and paid build output without deleting the `paid/` checkout.
9. With `paid/` checked out, `make screenshots` regenerates paid renders from the paid entry binary, and every existing paid baseline passes byte-for-byte (`make diff`). The user has approved every intentional standalone new-state diff; this SPEC's migration itself expects no diff.
10. The paid repository Makefile's `all` passes its workspace `fmt-check`, `clippy`, `test`, and no-fetch audit; public `make all` still passes with `paid/` checked out while remaining free-only.
11. A public audit of imports/sources yields no occurrences of `paid/`, private URL, license check, or company/policy gating strings in Rust code, and no Paid workspace source references public-private ownership assumptions outside the hook API.
12. In the submodule end state, `.gitmodules` names `paid` and the exact intended URL; the public HEAD pins an exact paid commit. A new paid commit appears first in the private repository history and then as a new public gitlink.
13. An authenticated developer can follow `git clone --recursive` (or `git submodule update --init`) and check out the paid branch before commit; a public-only developer can still complete requirement 1 without seeing paid implementation content.
14. Paid and free binaries never open a network listener, never add a network destination beyond IMAP TLS/optional LLM TLS, and never write secrets outside the governed `data/` path; release folders/zips contain no `data/` directory.
15. The migration commit leaves all established SPEC-009 acceptance criteria and screenshot gate outcomes unchanged.
16. A public-only checkout can run `make screenshots-free` successfully and regenerate the full free matrix; `make screenshots-paid` fails with the exact checkout hint. With `paid/` checked out, `make screenshots` regenerates both matrices and existing paid baselines remain unchanged.
17. A paid-less checkout runs `make release-free` and `make release-zip-free` to completion, while `make release` fails with the checkout hint and leaves no stale `release/<platform>/paid/` artifacts (§18.5, SPEC-008 §8.6).
17. With `paid/` checked out, the public version-bump flow updates `paid/mas-paid/Cargo.toml` and the paid `Cargo.lock` before completing. With `paid/` absent, it completes the public bump and prints an explicit paid-provisioning note; it never initializes, clones, or writes `paid/`.
18. The migrated public tests contain only default-free expiry/gating assertions; paid integration tests in the paid workspace execute the paid entry binary and cover unlimited quota, ungated mutations, and `gated: false`. Public paid-feature cfg checks and paid workspace tests both pass.
19. `mailbox_quota()`/`mailbox_is_gated()` no longer declare `const`; a compiler-enforced audit shows no const-context caller remains, while all existing quota/gating outputs stay unchanged.
