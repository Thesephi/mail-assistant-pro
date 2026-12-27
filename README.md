# mail-assistant-pro

A self-executable Rust app — frameless egui GUI + JSON CLI — that fetches mail over IMAP (TLS), tracks important conversations, and ships as per-platform `release/` folders that end users drop into an LLM harness workspace (Claude Code, Codex, OpenCode).

## Contributing

**Start with [AGENTS.md](AGENTS.md)** — it is the authoritative guide for human and AI contributors alike: the spec-first workflow, project structure, platform-adapter boundaries, auth & data rules, and the acceptance gate (visual snapshots, real-mailbox regression suite, release builds). This README deliberately does not restate any of it.

Quick orientation:

- **Spec first.** Every feature lives in `specs/` (`features/` or `cross-cutting/`); code must satisfy the spec's acceptance criteria and reference its spec ID (e.g. SPEC-001).
- **One entry point.** The `Makefile` is the sole SDLC entry point (no node/npm). Common commands: `make build`, `make run`, `make test`, `make screenshots` + `make diff`, `make all` (full CI gate), `make release-zip`.
- **Tiers.** Free and paid build profiles (SPEC-008). The paid implementation lives in a private submodule at `paid/` (SPEC-018); a checkout without it is a fully usable free-tier checkout.
- **Security & data.** The app runs no network server — the only outbound traffic is IMAP over TLS and an optional LLM endpoint. All app data (config, credentials, conversations) lives in `data/` inside the app folder, is gitignored, and secrets are never shown unmasked. See SPEC-004.

## License

[MIT](LICENSE) © 2026 Khang Dinh
