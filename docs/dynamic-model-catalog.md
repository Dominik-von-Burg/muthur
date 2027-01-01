# Dynamic provider model catalog (draft design)

## Problem

The coordinator model and effort fields use static choices in the Codex, Copilot and Claude adapters. New models such as Terra therefore do not appear automatically, even when the signed-in provider offers them. Codex and Copilot already discover worker models dynamically.

## Proposed behavior

- Query the selected provider when opening model settings, switching providers, or explicitly refreshing.
- Show all selectable models returned by the provider, using its display names where available and storing its exact model IDs.
- Show only reported reasoning efforts for the selected model. Distinguish unknown effort support from a known empty list.
- Preserve an unset value as the provider default. Do not silently replace a saved model or effort.
- Keep manual entry available when discovery is unavailable; report failures rather than presenting an empty catalog as success.
- Apply coordinator changes on its next start, preserving existing provider/session lifecycle rules.

## Implementation plan

1. Generalize the provider-neutral `AgentCli::worker_models()` capability in `crates/core/src/agent_cli.rs` to a shared model catalog. Preserve the existing worker and `mu agent models` behavior. Include exact IDs, optional display names, optional supported efforts and optional provider defaults; never fabricate metadata.
2. Reuse Codex's paginated `model/list` implementation in `crates/adapters/codex/src/lib.rs` (exclude hidden models for the picker) and Copilot's `models.list` implementation in `crates/adapters/copilot/src/lib.rs` (exclude disabled models). Keep existing native startup validation.
3. Claude Code: verify the Agent SDK's supportedModels initialization path against the installed CLI. Prefer the existing CLI structured protocol if it can reliably provide the catalog without a prompt or additional runtime dependency. Do not substitute the general Anthropic API model list for the signed-in Claude Code catalog. If discovery is unsupported, expose that explicitly and retain manual entry.
4. Replace static coordinator model/effort choice metadata in all three adapters with provider-neutral dynamic field handling. Inspect `crates/core/src/provider.rs` validation and `agent_cli.rs` coordinator model handling so static choices do not reject newly discovered IDs or efforts. Keep unrelated static choices unchanged.
5. Expose read-only discovery through the existing core/client boundary. The app should request the catalog asynchronously and render it, not call concrete provider APIs. Tag responses by provider/request generation so a late response cannot overwrite a newer selection. Respect provider-change locking and avoid holding settings locks across discovery.
6. Remove stale hardcoded model examples from help; point users to `mu agent models`. Do not change the persistent settings format unless necessary.

## Design decisions from review

### Catalog contract and validation

Use a provider-neutral result that distinguishes unsupported discovery, successful discovery (including an empty catalog), and failure. Each entry carries its exact selectable identifier, optional display name, optional effort list (unknown is distinct from empty), and optional default effort. Preserve provider-reported aliases and automatic routing entries verbatim; an unset setting is a separate UI choice, not a fabricated model ID. Do not resolve aliases to fixed IDs. Do not assume worker and coordinator eligibility are identical if a provider reports different capabilities.

Separate syntax validation from capability validation. The existing `check_model()` and `check_effort()` in `agent_cli.rs` call static field parsers; migrate those callers as well as the UI. Accept syntactically valid custom identifiers without requiring successful discovery, but reject known incompatible combinations before starting a session where native validation is available. Keep native validation authoritative and preserve existing worker behavior. Never persist a guessed effort or model.

When the model changes, retain an explicit effort only if the new model reports it as supported. Otherwise visibly flag the incompatibility and require the user to choose a supported effort or explicitly reset to provider default before saving. If support is unknown, offer manual entry with an unverified indication; if known empty, offer only the unset/default choice. Preserve previously saved unavailable values visibly, without silently rewriting them during refresh. Claude's adapter currently documents native effort downgrading; do not advertise unsupported efforts as effective or claim an actual effort unless confirmed by the provider.

### UI and lifecycle

Reuse the existing asynchronous integrations machinery in `crates/app/src/integrations.rs` (notably `integrations_ask`, `integrations_answered`, and request counters). Extend the existing read-only core/client path rather than introducing a separate UI service. Scope catalog responses to provider identity, executable/configuration context and request generation; discard stale responses on provider changes, dialog closure or newer refresh. If editing the provider executable affects discovery, refresh after that configuration is applied, not against an unrelated executable. Do not trigger discovery every frame or on unrelated state changes.

Load on opening the model settings, switching provider or explicit refresh. Keep only an in-memory snapshot for the current context; no persistent cache, background polling or new management subsystem. While refreshing, label any previous snapshot as stale; on failure keep saved settings visible and provide a retry and manual entry. A successful empty result must not look like an authentication failure.

Discovery must be bounded by a timeout and use existing provider connection/process ownership where possible. Clean up only temporary processes owned by discovery, including on timeout or cancellation; never terminate or restart a running coordinator or worker to populate settings. Avoid holding settings/session locks while waiting on provider I/O; use the existing provider-change lock ordering and recheck context before publishing results. Do not send inference prompts, request new permissions, change trust, write project files or modify provider configuration merely to discover models.

### Claude Code verification gate

Before implementing Claude discovery, capture the initialization request/response shape for a supported installed CLI version using the Agent SDK's supportedModels behavior as a reference. Verify authentication context, aliases, effort metadata (including unknown versus unsupported), no inference turn, and process cleanup on Windows and Linux. Prefer a documented supported mechanism; if the direct CLI handshake is private or unstable, explicitly document the compatibility risk and choose a supported integration or report discovery as unsupported. Do not add a Node runtime dependency without a separate decision. Do not claim all-provider dynamic discovery is complete until this gate is satisfied. Codex/Copilot can be implemented independently while this is investigated.

## Acceptance criteria

- A fictional newly released model returned by a mock provider appears in the coordinator dropdown without a code change.
- Selecting it exposes only its reported efforts and saves the exact ID.
- Default, custom, unavailable saved model, unsupported discovery, authentication failure, retry, and provider switching are covered.
- A delayed response from the old provider cannot populate the new provider's picker.
- Worker model discovery and coordinator startup validation remain functional; newly reported model IDs and efforts are not rejected by legacy static parsers.
- Switching between models with different effort support cannot silently save an incompatible effort; aliases, automatic routing and unset defaults round-trip unchanged.
- Known empty effort lists and unknown effort metadata produce distinct UI behavior.
- Timeout, cancellation, dialog closure, executable changes and stale responses are tested; existing sessions remain running and temporary processes are cleaned up.
- Refresh never rewrites settings, and unrelated state updates do not trigger discovery loops.
- No hardcoded production model or effort catalog remains; provider-specific syntax rules and protocol constants may remain.
- Discovery does not start an inference turn or alter user settings.
- Build and run the repository-required release tests, relevant adapter/e2e tests and Windows/Linux CI before marking the implementation ready.

## Review status

Design only. No runtime changes or tests in this draft. Claude CLI handshake and exact app/client integration still need verification. The existing integrations request mechanism has been identified for reuse. Terra's availability and identifier depend on the signed-in provider; neither is assumed here.
