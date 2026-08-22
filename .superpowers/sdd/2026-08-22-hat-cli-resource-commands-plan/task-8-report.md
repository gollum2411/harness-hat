# Task 8 report: canonical config initialization, path, and validation

## Implemented

- Added the canonical `ConfigCommand` grammar for `config init`, `config path [--json]`, and `config validate [PATH] [--json]`, while retaining the top-level legacy `init [PATH]` grammar.
- Added `config_cli` with:
  - a shared sample-config writer returning the path written;
  - non-prompting default/explicit path resolution;
  - stable non-secret path and validation views;
  - read-only global/workspace rules loading;
  - configured and remembered template-reference checks through the resolved template catalog;
  - text and versioned JSON output (`config` and `validation` payload keys).
- Split config loading into `load_internal(path, persist_instance_id)`, `load`, and `load_read_only`. The read-only path performs the existing parse, version, path expansion, Docker-directory, profile, workspace, and schema validation without instance-ID persistence or config lock/writeback. Keyring-state directory creation is also disabled for the read-only profile path.
- Shared the init operation with the legacy adapter. Legacy output remains exactly:
  - `config written to: ...`
  - `Run \`hat install\` to create and start the default background service.`
- Hardened default discovery to accept only regular files and added an explicit read-only rules-loader entry point.
- Added colocated parser, loader, validation, invalid-TOML/rules, remembered-template, JSON redaction, and byte-preservation tests.

## Verification evidence

- `hostdo output cargo test cli::tests::config_ --lib` was attempted once as the focused red parser run. Hostdo waited for developer approval and failed with `approval timed out (5 minutes)` after 300.13 seconds; no test result was produced.
- `hostdo output cargo test --lib` was attempted once for cumulative Task 8 verification. Hostdo waited for developer approval and failed with `approval timed out (5 minutes)` after 321.19 seconds; no test result was produced.
- Local `which cargo` and `which rustc` returned no executable, so local Cargo verification was unavailable.
- `git diff --check` completed successfully with no whitespace errors.

No Cargo pass is claimed. Cumulative Cargo verification debt from Tasks 1–7 remains and must be carried to final verification.

## Changed files

- `src/config_cli.rs`
- `src/lib.rs`
- `src/cli.rs`
- `src/main.rs`
- `src/config/load.rs`
- `src/manager.rs`
- `src/rules/core.rs`

## Self-review and concerns

The implementation intentionally emits only paths and aggregate counts in successful views; config contents, environment values, tokens, and rule payloads are not serialized. Explicit paths are never replaced by discovery and all discovery paths are non-prompting. Because hostdo approval prevented compilation/tests, the final verification pass must compile and run the focused tests before integration.
