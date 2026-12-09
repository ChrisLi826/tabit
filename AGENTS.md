# AGENTS.md

Guidelines for contributors and AI agents working in this repository.

## Token Cost Check (Required)

Before adding or modifying any feature, evaluate whether it causes extra AI token consumption and state the expected impact (none, bounded, or trade-off) before implementing.

Check these four areas whenever a change touches AI tabs, hooks, Tabit Chat, Planner, or cross-tab messaging:

1. **Per-turn injections**: Avoid injecting unchanged text on every user turn (such as `UserPromptSubmit` hooks or roster lists). Deduplicate against the last sent value and keep injected text minimal, because repeated injections compound across every subsequent turn in the conversation.
2. **Automatic AI wakeups**: Do not send automatic prompts or start extra AI turns when no AI reply is needed (for example, keep handoffs lazy when the last user message already has an answer, and write local files directly for non-comment UI edits instead of waking a chat).
3. **Fan-out and relay loops**: Keep message length caps, per-target slicing, and hop limits (`MAX_HOPS`, `TAB_MAX_HOPS`, decay windows) in place for cross-tab and group relays, and skip non-conversational status notes.
4. **Prompt and context budgets**: Cap handoff and snippet sizes, and include the relevant snippet directly in notifications when it avoids forcing the AI to read a much larger file.
