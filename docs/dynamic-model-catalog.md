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

## Acceptance criteria

- A fictional newly released model returned by a mock provider appears in the coordinator dropdown without a code change.
- Selecting it exposes only its reported efforts and saves the exact ID.
- Default, custom, unavailable saved model, unsupported discovery, authentication failure, retry, and provider switching are covered.
- A delayed response from the old provider cannot populate the new provider's picker.
- Worker model discovery and coordinator startup validation remain functional.
- Discovery does not start an inference turn or alter user settings.
- Build and run the repository-required release tests, relevant adapter/e2e tests and Windows/Linux CI before marking the implementation ready.

## Review status

Design only. No runtime changes or tests in this draft. Claude CLI handshake and exact app/client integration still need verification. Terra's availability and identifier depend on the signed-in provider; neither is assumed here.
