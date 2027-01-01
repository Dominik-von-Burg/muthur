# Dynamic provider model catalog

## Goal

Replace hardcoded coordinator model and thinking-level choices with the active provider's catalog. New models such as Terra should appear without a MUTHUR update when the signed-in provider exposes them.

## User experience

1. Open provider model settings: fetch the catalog asynchronously.
2. Select a model by provider display name (show its exact ID for identification).
3. Show the selected model's reported thinking levels.
4. Save using the existing settings format; changes apply on the next coordinator start.

Refresh on opening, provider/context changes or explicit retry. Preserve an unset setting as the provider default, distinct from provider-reported aliases or automatic routing options. Store exact IDs, not resolved aliases.

Keep saved unavailable values visible and allow unrelated settings to be saved unchanged. When editing the model/effort pair, flag known incompatible combinations and require an explicit supported choice or reset. Unknown effort support (including an unresolved default model) permits unverified manual entry; known empty support offers only the unset effort. Never silently substitute a model or effort. If discovery fails or is unsupported, explain why and allow manual entry. Distinguish a successful empty catalog from failure.

## Implementation

- Generalize `AgentCli::worker_models()` in `crates/core/src/agent_cli.rs` into a shared provider-neutral catalog, preserving worker behavior and `mu agent models`. Return exact IDs, optional display names, optional effort lists (unknown differs from empty), and optional reported defaults. Distinguish unsupported, success and failure. Respect any provider-reported coordinator/worker eligibility differences.
- Codex: reuse paginated `model/list`, excluding hidden entries from the picker. Copilot: reuse `models.list`, excluding disabled entries. Keep native startup validation.
- Claude Code: verify the Agent SDK `supportedModels` mechanism against the installed CLI before implementing. Verify aliases, effort metadata, authentication, no inference and process cleanup on Windows/Linux. Prefer a supported interface; document any private protocol compatibility risk. If unsupported, retain manual entry and report the limitation. Do not add a Node dependency without a separate decision or use the general Anthropic REST catalog as a substitute. Codex and Copilot need not wait for this investigation.
- Replace static coordinator model/effort choices and update `check_model()`, `check_effort()` and their callers to separate syntax from capability validation. Keep native validation authoritative; do not reject syntactically valid custom values solely because discovery failed. Reject known incompatible combinations when editing or where native startup validation permits. Do not advertise Claude's unsupported efforts as effective (the existing adapter documents native downgrading).
- Extend the existing core/client read-only path and asynchronous integrations panel (`integrations_ask`, `integrations_answered`, request counters). Keep provider-specific logic in adapters. Remove stale hardcoded model/effort catalogs and help examples; preserve unrelated static settings.

## Safety and reliability

Use bounded discovery timeouts and clean up only discovery-owned processes on completion, timeout or cancellation. Never interrupt existing sessions, send inference prompts, change trust or permissions, or modify provider/project settings for discovery. Follow existing provider-change lock ordering; avoid holding settings/session locks during provider I/O.

Associate responses with the provider, executable/configuration context and request generation. Discard stale results after switching context, closing the dialog or refreshing. Query the configured executable; refresh after executable changes are applied. Avoid duplicate in-flight requests for the same context where practical and do not query on every frame or unrelated state change. Keep at most a transient snapshot for the current context, marked stale during refresh/failure.

No persistent cache, polling service, new management subsystem or settings migration is required. Provider change notifications and richer metadata are optional follow-ups, not prerequisites.

## Acceptance tests

- A fictional new provider model and effort appear and save without hardcoded choices; existing worker discovery and startup validation still work.
- Model changes, incompatible efforts, unknown versus empty support, unresolved defaults, aliases, automatic routing and manual values behave as described.
- Unavailable saved values survive refresh and unrelated settings edits; discovery failure, unsupported discovery, empty results and retry are distinct.
- Provider/executable changes, delayed responses, cancellation and timeouts do not corrupt settings or disrupt running sessions; temporary processes are cleaned up and discovery sends no inference prompt.
- Run repository-required release tests, relevant adapter/e2e tests and Windows/Linux CI before marking implementation ready.

## Status

Design only; runtime changes and tests are pending. Claude discovery remains unverified and is not a blocker for Codex/Copilot. Exact app/client wiring must be confirmed during implementation. Terra's availability and identifier depend on the signed-in provider.
