# mail-assistant-pro — sole SDLC entry point (SPEC-006 §6.12).
# No node/npm anywhere. All Rust lives in rust-app/.

CARGO        := cargo
CARGO_HOME   ?= $(HOME)/.cargo
CRATE_DIR    := rust-app
BIN_NAME     := mail-assistant-pro
RELEASE_DIR  := release

# Host platform folder: darwin | linux | win
UNAME_S      := $(shell uname -s)
ifeq ($(UNAME_S),Darwin)
  PLATFORM    := darwin
else ifeq ($(UNAME_S),Linux)
  PLATFORM    := linux
else
  PLATFORM    := win
endif

CARGOFLAGS   :=
ifneq ($(CARGO_HOME),)
  export CARGO_HOME
endif

# ── macOS code signing (SPEC-008 §8.6.1) ────────────────────────────
# Ad-hoc/linker-signed binaries are blocked by Gatekeeper on other Macs
# ("Apple could not verify …"). For a trusted release, set the Developer ID
# application identity, e.g.:
#   make release DEVELOPER_IDENTITY="Developer ID Application: Name (TEAMID)"
# Optionally notarize + staple (one-time setup:
#   xcrun notarytool store-credentials <profile> --apple-id <email> --team-id <TEAMID>):
#   make release DEVELOPER_IDENTITY="…" NOTARIZE=1 NOTARY_PROFILE=<profile>
DEVELOPER_IDENTITY ?=
NOTARIZE           ?= 0
NOTARY_PROFILE     ?= mail-assistant-pro-notary

# Unsigned releases get a visible `-evaluation` suffix so an internal build
# is never mistaken for a trusted one (SPEC-008 §8.6.1). Evaluated at parse
# time, so command-line overrides (make release DEVELOPER_IDENTITY=…) work.
ifeq ($(strip $(DEVELOPER_IDENTITY)),)
  DIST_BIN := $(BIN_NAME)-evaluation
else
  DIST_BIN := $(BIN_NAME)
endif

.PHONY: all build build-free build-paid run test fmt fmt-check clippy audit platform-check tier-check screenshots screenshots-free screenshots-paid diff diff-visual release release-zip clean release-major release-minor release-patch

# Build profiles (SPEC-008 §8.2). No default cargo profile: bare `cargo build`
# fails loudly; the Makefile always pins a profile explicitly.
FREE_FLAGS := --no-default-features --features profile-free

PAID_DIR    := paid
PAID_BIN    := $(PAID_DIR)/target/debug/$(BIN_NAME)
PAID_FEATURES := $(shell awk '/^\[features\./ { name = $$0; sub(/^\[features\./, "", name); sub(/\]$$/, "", name); getline; if ($$0 ~ /tier[[:space:]]*=[[:space:]]*"paid"/) print name }' $(CRATE_DIR)/tiers.toml)

# ── Tier license document (SPEC-008 §8.6) ───────────────────────────
# Each assembled tier folder ships its governing license document: the
# free tier the repo MIT LICENSE; the paid tier the private workspace's
# proprietary EULA.md. Lazily expanded (=): TIER is set by the caller
# of _assemble_release / the AGENTS.md render step.
TIER_LICENSE_SRC  = $(if $(filter paid,$(TIER)),$(PAID_DIR)/EULA.md,LICENSE)
TIER_LICENSE_LINE = $(if $(filter paid,$(TIER)),EULA.md           — end-user license agreement (proprietary; all rights reserved),LICENSE           — MIT license)

## CI entry point (SPEC-006 §6.12): fmt-check, clippy, test, audit,
## platform-boundary check (SPEC-010 §10.4), and tier boundary check
## (SPEC-018 §18.4/§18.5).
all: fmt-check clippy test audit platform-check tier-check

## Tray-related OS cfg must stay in src/platform/ (SPEC-010 §10.4).
## Non-tray target cfg (crypto backends, locale detection, file modes) is
## out of scope, so the gate only inspects files that use tray identifiers.
platform-check:
	@bad=$$(for f in $$(grep -rlE 'tray_icon|TrayIcon|TrayAction|Tray::|platform::tray' $(CRATE_DIR)/src --include='*.rs' | grep -v '^$(CRATE_DIR)/src/platform/' || true); do \
		grep -HnE 'cfg\((target_os|windows|unix)' "$$f" || true; \
	done); \
	if [ -n "$$bad" ]; then \
		echo "platform boundary violated (SPEC-010 §10.4): move tray target cfg under $(CRATE_DIR)/src/platform/"; \
		echo "$$bad"; \
		exit 1; \
	fi
	@echo "platform boundary ok"

build: build-free

build-free:
	$(CARGO) build $(CARGOFLAGS) $(FREE_FLAGS) --manifest-path $(CRATE_DIR)/Cargo.toml

## Paid builds delegate to the private workspace (SPEC-018 §18.5).
build-paid:
	@if [ ! -f "$(PAID_DIR)/Cargo.toml" ]; then \
		echo "paid/ is not checked out — run: git submodule update --init"; \
		exit 1; \
	fi
	$(MAKE) --no-print-directory -C $(PAID_DIR) build

run: build-free
	$(CRATE_DIR)/target/debug/$(BIN_NAME)

test:
	$(CARGO) test $(CARGOFLAGS) $(FREE_FLAGS) --manifest-path $(CRATE_DIR)/Cargo.toml

fmt:
	$(CARGO) fmt --manifest-path $(CRATE_DIR)/Cargo.toml

fmt-check:
	$(CARGO) fmt --check --manifest-path $(CRATE_DIR)/Cargo.toml

clippy:
	$(CARGO) clippy $(CARGOFLAGS) $(FREE_FLAGS) --manifest-path $(CRATE_DIR)/Cargo.toml -- -D warnings

## No paid feature name may form a public behavioral cfg, and the public
## Rust graph must stay independent of the private checkout (SPEC-018 §18.4).
tier-check:
	@bad=""; \
	for f in $$(find $(CRATE_DIR)/src $(CRATE_DIR)/tests -name '*.rs' -type f | sort); do \
		for name in $(PAID_FEATURES); do \
			matches=$$(grep -nE $$'cfg.*feature[[:space:]]*=[[:space:]]*"'$$name'"' "$$f" || true); \
			if [ -n "$$matches" ]; then \
				bad="$$bad$(CRATE_DIR): $$matches\n"; \
			fi; \
		done; \
	done; \
	if [ -n "$$bad" ]; then \
		echo "tier boundary violated (SPEC-018 §18.4): paid feature used in a behavioral cfg"; \
		printf '%b' "$$bad"; \
		exit 1; \
	fi; \
	bad=$$(grep -RInE -- 'paid/' $(CRATE_DIR)/Cargo.toml $(CRATE_DIR)/build.rs $(CRATE_DIR)/src $(CRATE_DIR)/tests || true); \
	if [ -n "$$bad" ]; then \
		echo "tier boundary violated (SPEC-018 §18.1): public Rust graph references paid/"; \
		echo "$$bad"; \
		exit 1; \
	fi; \
	echo "tier boundary ok"

audit:
	cd $(CRATE_DIR) && $(CARGO) audit --no-fetch

# Render every view x state x theme for both build profiles (SPEC-006 §6.9,
# SPEC-008 §8.7): 2 tiers x (config x 4 states + config x 1 fetching state
# + mailboxes x 5 states + SPEC-012 provider states (3 add-form + 1 config))
# x 2 themes = 56 PNGs, stored under screenshots/<tier>/<theme>/.
screenshots: screenshots-free screenshots-paid

screenshots-free: build-free
	@mkdir -p screenshots/free/light screenshots/free/dark
	@for view in config; do \
	  for state in empty filled error saved; do \
	    for theme in light dark; do \
	      out="screenshots/free/$$theme/SPEC-006-$$view-$$state-$$theme.png"; \
	      echo "rendering $$out"; \
	      ./$(CRATE_DIR)/target/debug/$(BIN_NAME) \
	        --screenshot "$$out" --view $$view --state $$state --theme $$theme; \
	    done; \
	  done; \
	done

	@for theme in light dark; do \
	  out="screenshots/free/$$theme/SPEC-001-config-fetching-$$theme.png"; \
	  echo "rendering $$out"; \
	  ./$(CRATE_DIR)/target/debug/$(BIN_NAME) \
	    --screenshot "$$out" --view config --state fetching --theme $$theme; \
	done

	@for state in empty filled error saved add-form; do \
	  for theme in light dark; do \
	    out="screenshots/free/$$theme/SPEC-009-mailboxes-$$state-$$theme.png"; \
	    echo "rendering $$out"; \
	    ./$(CRATE_DIR)/target/debug/$(BIN_NAME) \
	      --screenshot "$$out" --view mailboxes --state $$state --theme $$theme; \
	  done; \
	done

# SPEC-012 §12.8: provider detection / selection states (free tier).
	@for state in add-form-detected add-form-unknown add-form-unsupported; do \
	  for theme in light dark; do \
	    out="screenshots/free/$$theme/SPEC-012-$$state-$$theme.png"; \
	    echo "rendering $$out"; \
	    ./$(CRATE_DIR)/target/debug/$(BIN_NAME) \
	      --screenshot "$$out" --view mailboxes --state $$state --theme $$theme; \
	  done; \
	done

	@for theme in light dark; do \
	  out="screenshots/free/$$theme/SPEC-012-config-provider-lark-$$theme.png"; \
	  echo "rendering $$out"; \
	  ./$(CRATE_DIR)/target/debug/$(BIN_NAME) \
	    --screenshot "$$out" --view config --state config-provider-lark --theme $$theme; \
	done

screenshots-paid: build-paid
	@mkdir -p screenshots/paid/light screenshots/paid/dark
	@for view in config; do \
	  for state in empty filled error saved; do \
	    for theme in light dark; do \
	      out="screenshots/paid/$$theme/SPEC-006-$$view-$$state-$$theme.png"; \
	      echo "rendering $$out"; \
	      $(PAID_BIN) \
	        --screenshot "$$out" --view $$view --state $$state --theme $$theme; \
	    done; \
	  done; \
	done

	@for theme in light dark; do \
	  out="screenshots/paid/$$theme/SPEC-001-config-fetching-$$theme.png"; \
	  echo "rendering $$out"; \
	  $(PAID_BIN) \
	    --screenshot "$$out" --view config --state fetching --theme $$theme; \
	done

	@for state in empty filled error saved add-form; do \
	  for theme in light dark; do \
	    out="screenshots/paid/$$theme/SPEC-009-mailboxes-$$state-$$theme.png"; \
	    echo "rendering $$out"; \
	    $(PAID_BIN) \
	      --screenshot "$$out" --view mailboxes --state $$state --theme $$theme; \
	  done; \
	done

# SPEC-012 §12.8: provider detection / selection states (paid tier).
	@for state in add-form-detected add-form-unknown add-form-unsupported; do \
	  for theme in light dark; do \
	    out="screenshots/paid/$$theme/SPEC-012-$$state-$$theme.png"; \
	    echo "rendering $$out"; \
	    $(PAID_BIN) \
	      --screenshot "$$out" --view mailboxes --state $$state --theme $$theme; \
	  done; \
	done

	@for theme in light dark; do \
	  out="screenshots/paid/$$theme/SPEC-012-config-provider-lark-$$theme.png"; \
	  echo "rendering $$out"; \
	  $(PAID_BIN) \
	    --screenshot "$$out" --view config --state config-provider-lark --theme $$theme; \
	done

# Pixel-diff current renders against committed baselines.
# Baselines are the SPEC-*.png files tracked in git; new renders are
# generated fresh by `make screenshots` and must be committed after approval.
diff:
	@echo "Comparing rendered screenshots against committed baselines..."
	@fail=0; \
	for f in screenshots/free/*/*.png screenshots/paid/*/*.png; do \
	  if git cat-file -e "HEAD:$$f" 2>/dev/null; then \
	    if ! git show "HEAD:$$f" | cmp -s - "$$f"; then \
	      echo "DIFF: $$f"; fail=1; \
	    fi; \
	  else \
	    echo "NEW:  $$f (not yet committed)"; \
	  fi; \
	done; \
	if [ $$fail -ne 0 ]; then echo "Diffs found."; exit 1; fi; \
	echo "No diffs against committed baselines."

## Visual diff report vs the committed baselines: for every changed screenshot
## prints the changed-pixel count/fraction and writes a base|new|diff-map
## triptych into release/diff-report/ (gitignored). Complements `make diff`,
## which only reports WHICH files differ (AGENTS.md acceptance gate item 2).
diff-visual:
	@mkdir -p $(RELEASE_DIR)/diff-report
	@TMP=$$(mktemp -d); \
	changed=0; identical=0; \
	for f in $$(git ls-files screenshots | grep '\.png$$'); do \
	  git show "HEAD:$$f" > "$$TMP/base.png" 2>/dev/null || continue; \
	  if cmp -s "$$TMP/base.png" "$$f"; then identical=$$((identical+1)); continue; fi; \
	  changed=$$((changed+1)); \
	  metric=$$(magick compare -metric AE "$$TMP/base.png" "$$f" "$$TMP/diff.png" 2>&1 || true); \
	  name=$$(basename "$$f" .png); \
	  magick "$$TMP/base.png" "$$f" "$$TMP/diff.png" -resize 700x700! +append "$(RELEASE_DIR)/diff-report/$$name-triptych.png"; \
	  printf '%s  changed-pixels=%s\n' "$$f" "$$metric"; \
	done; \
	rm -rf "$$TMP"; \
	echo "$$changed changed, $$identical identical against HEAD"

# Release assembles both tiers per platform (SPEC-008 §8.6):
#   release/<platform>/free/ and release/<platform>/paid/
# Tier folders are wiped at start so a failed run never leaves stale
# artifacts from an earlier release (SPEC-008 §8.6 v0.21).
release: _wipe-release _release-free _release-paid

# Free-only release path for checkouts without the paid submodule
# (SPEC-018 §18.5): zero paid requirement.
release-free: _wipe-release-free _release-free

# ── macOS universal release binary (SPEC-008 §8.6.4) ─────────────────
# Darwin releases ship one universal (arm64 + x86_64) Mach-O per tier:
# the aarch64 slice uses the default toolchain, the x86_64 slice uses the
# rustup `stable` toolchain (prerequisite: `rustup target add
# x86_64-apple-darwin`; Homebrew's rust only ships aarch64 std). RUSTC is
# pinned so cargo cannot resolve the host rustc from PATH.
RUSTUP_BIN  := $(HOME)/.cargo/bin
X8664_CARGO := $(RUSTUP_BIN)/cargo
X8664_RUSTC := $(shell $(RUSTUP_BIN)/rustup which rustc --toolchain stable 2>/dev/null)

_release-free:
ifeq ($(UNAME_S),Darwin)
	@$(MAKE) --no-print-directory _release_universal TIER=free FLAGS="$(FREE_FLAGS)"
	@$(MAKE) --no-print-directory _assemble_release TIER=free BIN=$(CRATE_DIR)/target/release/$(BIN_NAME)-free
else
	$(CARGO) build --release $(CARGOFLAGS) $(FREE_FLAGS) --manifest-path $(CRATE_DIR)/Cargo.toml
	@cp $(CRATE_DIR)/target/release/$(BIN_NAME) $(CRATE_DIR)/target/release/$(BIN_NAME)-free
	@$(MAKE) --no-print-directory _assemble_release TIER=free BIN=$(CRATE_DIR)/target/release/$(BIN_NAME)-free
endif

_release-paid:
ifeq ($(UNAME_S),Darwin)
	@if [ ! -f "$(PAID_DIR)/Cargo.toml" ]; then \
		echo "paid/ is not checked out — run: git submodule update --init"; \
		exit 1; \
	fi
	@$(MAKE) --no-print-directory -C $(PAID_DIR) release-universal
	@$(MAKE) --no-print-directory _assemble_release TIER=paid BIN=$(PAID_DIR)/target/release/$(BIN_NAME)
else
	@if [ ! -f "$(PAID_DIR)/Cargo.toml" ]; then \
		echo "paid/ is not checked out — run: git submodule update --init"; \
		exit 1; \
	fi
	$(MAKE) --no-print-directory -C $(PAID_DIR) build-release
	@$(MAKE) --no-print-directory _assemble_release TIER=paid BIN=$(PAID_DIR)/target/release/$(BIN_NAME)
endif

# Internal: build $(TIER) for both macOS arches and lipo them into
# target/release/$(BIN_NAME)-$(TIER).
_release_universal:
	@if [ -z "$(X8664_RUSTC)" ]; then \
	  echo "ERROR: no rustup toolchain with the x86_64-apple-darwin std found."; \
	  echo "       Run: rustup target add x86_64-apple-darwin"; exit 1; \
	fi
	$(CARGO) build --release $(CARGOFLAGS) $(FLAGS) --manifest-path $(CRATE_DIR)/Cargo.toml --target aarch64-apple-darwin
	RUSTUP_TOOLCHAIN=stable RUSTC="$(X8664_RUSTC)" $(X8664_CARGO) build --release $(CARGOFLAGS) $(FLAGS) --manifest-path $(CRATE_DIR)/Cargo.toml --target x86_64-apple-darwin
	lipo -create -output $(CRATE_DIR)/target/release/$(BIN_NAME)-$(TIER) \
	  $(CRATE_DIR)/target/aarch64-apple-darwin/release/$(BIN_NAME) \
	  $(CRATE_DIR)/target/x86_64-apple-darwin/release/$(BIN_NAME)
	@echo "Universal $(TIER) binary: $$(lipo -archs $(CRATE_DIR)/target/release/$(BIN_NAME)-$(TIER))"

# Internal: copy one tier build into release/<platform>/<tier>/ and render AGENTS.md.
_assemble_release:
	@mkdir -p $(RELEASE_DIR)/$(PLATFORM)/$(TIER)
	@# Never ship stale runtime data: a binary run from this folder creates
	@# data/ here (config + credentials, SPEC-004). Wipe it so `make release`
	@# output — and any release-zip — is always clean.
	@rm -rf $(RELEASE_DIR)/$(PLATFORM)/$(TIER)/data
	@# Drop a stale binary under the other name so a tier folder never mixes
	@# a signed `$(BIN_NAME)` with an old `-evaluation` copy (SPEC-008 §8.6.1).
	@rm -f $(RELEASE_DIR)/$(PLATFORM)/$(TIER)/$(BIN_NAME) $(RELEASE_DIR)/$(PLATFORM)/$(TIER)/$(BIN_NAME)-evaluation
	@# Drop runtime-generated launcher .app bundles: run.command rebuilds them
	@# fresh from the current binary on every GUI launch, so shipping one
	@# would embed a stale binary from an earlier run (SPEC-008 §8.6.3).
	@find $(RELEASE_DIR)/$(PLATFORM)/$(TIER) -maxdepth 1 \
	  \( -name '*.app' -o -name '.*.app' \) -exec rm -rf {} + 2>/dev/null || true
	@cp $(BIN) $(RELEASE_DIR)/$(PLATFORM)/$(TIER)/$(DIST_BIN)
	@$(MAKE) --no-print-directory _sign_release \
	  BIN=$(RELEASE_DIR)/$(PLATFORM)/$(TIER)/$(DIST_BIN) \
	  TIER_DIR=$(RELEASE_DIR)/$(PLATFORM)/$(TIER)
	@# Bundle icon (SPEC-008 §8.6.2), darwin only: run.command copies it
	@# into the launcher .app as Contents/Resources/AppIcon.icns (see the
	@# run.command rendering block in this recipe).
	@# Copy bundled language packs (i18n/<locale>/messages.yaml) into release.
	@if [ -d "$(CRATE_DIR)/i18n" ]; then \
	  rm -rf $(RELEASE_DIR)/$(PLATFORM)/$(TIER)/i18n; \
	  cp -R $(CRATE_DIR)/i18n $(RELEASE_DIR)/$(PLATFORM)/$(TIER)/i18n; \
	fi
	@# Bundle the tier license document (SPEC-008 §8.6): free ships the
	@# repo MIT LICENSE; paid ships the private workspace EULA.md. Fail
	@# loudly if the source document is missing.
	@if [ ! -f "$(TIER_LICENSE_SRC)" ]; then \
	  echo "ERROR: tier license document missing: $(TIER_LICENSE_SRC)"; exit 1; \
	fi
	@cp "$(TIER_LICENSE_SRC)" "$(RELEASE_DIR)/$(PLATFORM)/$(TIER)/"
	@WVERSION=$$($(BIN) --version); \
	if [ "$(PLATFORM)" = "darwin" ]; then \
	  sed -e 's/{{platform}}/$(PLATFORM)/g' \
	      -e 's/{{binary}}/$(DIST_BIN)/g' \
	      -e 's/{{tier}}/$(TIER)/g' \
	      -e "s/{{version}}/$$WVERSION/g" \
	      run.command.tmpl > $(RELEASE_DIR)/$(PLATFORM)/$(TIER)/run.command; \
	  chmod 755 $(RELEASE_DIR)/$(PLATFORM)/$(TIER)/run.command; \
	  if grep -q '{{' $(RELEASE_DIR)/$(PLATFORM)/$(TIER)/run.command; then \
	    echo "ERROR: Unsubstituted {{placeholder}} in run.command"; exit 1; \
	  fi; \
	  cp $(CRATE_DIR)/assets/AppIcon.icns $(RELEASE_DIR)/$(PLATFORM)/$(TIER)/AppIcon.icns; \
	else \
	  rm -f $(RELEASE_DIR)/$(PLATFORM)/$(TIER)/run.command $(RELEASE_DIR)/$(PLATFORM)/$(TIER)/AppIcon.icns; \
	fi
	@VERSION=$$($(BIN) --version); \
	 DATE=$$(date -u '+%Y-%m-%d'); \
	sed -e 's/{{platform}}/$(PLATFORM)/g' \
	    -e 's/{{binary}}/$(DIST_BIN)/g' \
	    -e 's/{{tier}}/$(TIER)/g' \
	    -e "s/{{version}}/$$VERSION/g" \
	    -e "s/{{build_date}}/$$DATE/g" \
	    -e "s|{{license_line}}|$(TIER_LICENSE_LINE)|" \
	    RELEASE_AGENTS.md > $(RELEASE_DIR)/$(PLATFORM)/$(TIER)/AGENTS.md; \
	if grep -q '{{' $(RELEASE_DIR)/$(PLATFORM)/$(TIER)/AGENTS.md; then \
	  echo "ERROR: Unsubstituted {{placeholder}} in AGENTS.md"; exit 1; \
	fi; \
	echo "Assembled $(RELEASE_DIR)/$(PLATFORM)/$(TIER)/" && \
	echo "  Version:   $$VERSION" && \
	echo "  Build date: $$DATE" && \
	echo "  Platform:  $(PLATFORM)"

# Internal: sign (and optionally notarize) a release binary — SPEC-008 §8.6.1.
_sign_release:
	@if [ "$(PLATFORM)" != "darwin" ]; then exit 0; fi; \
	if [ -z "$(DEVELOPER_IDENTITY)" ]; then \
	  echo "WARNING: DEVELOPER_IDENTITY not set — shipping $(DIST_BIN) with its ad-hoc linker signature."; \
	  echo "         Gatekeeper on other Macs will block it (\"Apple could not verify …\"); see the"; \
	  echo "         quarantine workaround in the shipped AGENTS.md (SPEC-007 §7.7)."; \
	  echo "         For a trusted build: make release DEVELOPER_IDENTITY=\"Developer ID Application: …\" [NOTARIZE=1]"; \
	else \
	  echo "Signing $(BIN) with $(DEVELOPER_IDENTITY)"; \
	  codesign --force --options runtime --timestamp --sign "$(DEVELOPER_IDENTITY)" "$(BIN)"; \
	  codesign --verify --strict --verbose=2 "$(BIN)"; \
	  if [ "$(NOTARIZE)" = "1" ]; then \
	    echo "Submitting $(TIER) tier to notarytool (profile: $(NOTARY_PROFILE))..."; \
	    ZIP=$$(mktemp -d)/$(TIER)-notarize.zip; \
	    ditto -c -k --keepParent "$(TIER_DIR)" "$$ZIP"; \
	    xcrun notarytool submit "$$ZIP" --keychain-profile "$(NOTARY_PROFILE)" --wait; \
	    xcrun stapler staple "$(BIN)"; \
	    xcrun stapler validate "$(BIN)"; \
	    rm -f "$$ZIP"; \
	  fi; \
	fi

# Zipped distribution artifact (SPEC-008 §8.6.3): one zip per profile at
#   release/<binary>-<platform>-<tier>-<version>.zip
# wrapping the freshly assembled release/<platform>/<tier>/ folder in a
# top-level <binary>/ directory (the zip name carries all the identity).
# Depends on `release`, so artifacts are always built, assembled and
# (on darwin) signed before zipping — never a stale folder.
release-zip: release _zip-free _zip-paid

# Free-tier-only zip; no paid checkout required (SPEC-018 §18.5).
release-zip-free: release-free _zip-free

_wipe-release:
	@rm -rf $(RELEASE_DIR)/$(PLATFORM)/free $(RELEASE_DIR)/$(PLATFORM)/paid

_wipe-release-free:
	@rm -rf $(RELEASE_DIR)/$(PLATFORM)/free

_zip-free:
	$(MAKE) --no-print-directory _zip_release TIER=free BIN=$(CRATE_DIR)/target/release/$(BIN_NAME)-free

_zip-paid:
	$(MAKE) --no-print-directory _zip_release TIER=paid BIN=$(PAID_DIR)/target/release/$(BIN_NAME)

# Internal: zip one tier's assembled folder into release/<binary>-<platform>-<tier>-<version>.zip.
# Uses `zip -r -X` on every platform: -X drops extended attributes, so no
# ._* AppleDouble sidecar entries end up in the archive and the extracted
# content is exactly the tier folder. Unix exec bits and the Mach-O payload
# (incl. any code signature) are preserved; the ditto/xattr-preserving zip
# that notarytool needs is created separately in _sign_release.
_zip_release:
	@SRC=$(RELEASE_DIR)/$(PLATFORM)/$(TIER); \
	if [ ! -d "$$SRC" ]; then echo "ERROR: $$SRC missing — run make release first"; exit 1; fi; \
	VERSION=$$($(BIN) --version | awk '{print $$2}'); \
	if [ -z "$$VERSION" ]; then echo "ERROR: cannot read version from $(BIN)"; exit 1; fi; \
	NAME=$(BIN_NAME); \
	TMP=$$(mktemp -d); \
	cp -R $$SRC $$TMP/$$NAME; \
	ZIP=$(CURDIR)/$(RELEASE_DIR)/$(BIN_NAME)-$(PLATFORM)-$(TIER)-$$VERSION.zip; \
	rm -f "$$ZIP"; \
	(cd "$$TMP" && zip -r -q -X "$$ZIP" "$$NAME" -x "*.DS_Store"); \
	rm -rf "$$TMP"; \
	echo "Zipped $$ZIP"

clean:
	$(CARGO) clean --manifest-path $(CRATE_DIR)/Cargo.toml
	@if [ -f "$(PAID_DIR)/Cargo.toml" ]; then \
		$(CARGO) clean --manifest-path $(PAID_DIR)/Cargo.toml; \
	fi
	@rm -rf $(RELEASE_DIR)
	@rm -rf $(PAID_DIR)/target
	@rm -f $(CRATE_DIR)/target/release/$(BIN_NAME)-free

# ── Semver bump + release ────────────────────────────────────────────
# Usage: make release-major  |  make release-minor  |  make release-patch

BUMP_FILE := $(CRATE_DIR)/Cargo.toml

release-patch:
	@$(MAKE) _bump BUMP_FILE=$(BUMP_FILE) LEVEL=patch
	@$(MAKE) release

release-minor:
	@$(MAKE) _bump BUMP_FILE=$(BUMP_FILE) LEVEL=minor
	@$(MAKE) release

release-major:
	@$(MAKE) _bump BUMP_FILE=$(BUMP_FILE) LEVEL=major
	@$(MAKE) release

.PHONY: _bump _sign_release _zip-free _zip-paid _zip_release _wipe-release _wipe-release-free
_bump:
	@OLD=$$(grep '^version = "' $(BUMP_FILE) | head -1 | sed 's/version = "//;s/"//'); \
	 MAJOR=$$(echo "$$OLD" | cut -d. -f1); \
	 MINOR=$$(echo "$$OLD" | cut -d. -f2); \
	 PATCH=$$(echo "$$OLD" | cut -d. -f3); \
	 if [ "$(LEVEL)" = "patch" ]; then PATCH=$$((PATCH + 1)); \
	 elif [ "$(LEVEL)" = "minor" ]; then MINOR=$$((MINOR + 1)); PATCH=0; \
	 elif [ "$(LEVEL)" = "major" ]; then MAJOR=$$((MAJOR + 1)); MINOR=0; PATCH=0; \
	 fi; \
	 NEW="$${MAJOR}.$${MINOR}.$${PATCH}"; \
	 echo "Bumping version: $$OLD → $$NEW"; \
	 sed -i '' "s/version = \"$$OLD\"/version = \"$$NEW\"/" $(BUMP_FILE); \
	 echo "Updated $(BUMP_FILE) to $$NEW"
