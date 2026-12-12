# oxlint advisory-warn backlog

`.oxlintrc.json` carries a small set of rules deliberately set to `warn`
(advisory: `npm run lint:ox` exits 0 on warnings; CI runs lint scripts
without `--max-warnings`, and warn-level deviations are the documented
receipts convention). This page records the one rule that arrived with a
known, counted backlog so the cleanup pass has an accurate inventory —
commit-message ledgers drift; this file is the durable record.

## `react/memo-dependencies` (added warn 2026-12-11, PR #973)

The rule exists in both the previous 1.89 lock resolution and oxlint
1.97 — on the 1.89 tree it fired 0 sites; the 1.97 tree fires the 17
counted below. It sits in the `suspicious` category with an empty
default column in both versions, so it is not enabled at default
severity at all: the explicit `warn` line is an opt-in tracking rule,
not a downgrade of a default error. It fires **17 sites across 7 files**
on the 2026-12-11 tree (re-measure from `pinvou3-app/` with
`npx oxlint src -f unix | grep memo-dependencies | cut -d: -f1 | sort | uniq -c`
before editing). For the whole-tree census: `npx oxlint src` reported
**445 warnings, 0 errors** at the 2026-12-12 re-measure (323 files, 291
rules) — this section's memo-dependencies count is the tracked subset of
that total:

- `src/features/chat/ChatView.jsx` × 10 (lines ≈1417, 1596, 1797, 2496,
  2544, 2563, 2854, 2894, 2940, 2981)
- `src/features/knowledge/KnowledgeView.jsx` × 2 (≈508, 580)

- `src/features/artifacts/EditableMarkdownPreview.jsx` × 1 (≈201)
- `src/features/conversation/ConversationTimeline.jsx` × 1 (≈124)
- `src/features/codex/CodeViewerContent.jsx` × 1 (≈86)
- `src/features/codex/LazyCodexAcpView.jsx` × 1 (≈55)
- `src/features/codex/CodexAcpView.jsx` × 1 (≈1089)

Cleanup guidance: each hit is a missing or extra dependency array entry on
a `useMemo`/`useCallback`. Fix the dependency array (or restructure the
computation) rather than suppressing the rule; after the last site is
cleared, flip the rule to `error` in `.oxlintrc.json` and delete this
section.
