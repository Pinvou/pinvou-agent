# Pinvou CodeWhale Fork Policy

> Updated: 2026-12-31. The transition window is closed: the fork-carried 2026-12 Bing search hardening batch pinned by this parent (16 DCO-signed commits incl. two review rounds) merged into `pinvou3-clean` through its CodeWhale-side public PR, and the parent consumes the public commits merged after it (#126/#140/#188/#204, #209, the 2026-12-17 batch #211/#210/#212/#203, the 2026-12-24 batch #215/#216/#217/#219/#222/#220/#213/#214/#221/#227/#183/#231/#228/#208, and the 2026-12-31 batch #238/#184/#218/#235/#239/#240); the gitlink stays equal to the public maintenance branch head `a58c68ee59`.
> Canonical Chinese policy: [`docs/fork-policy.md`](fork-policy.md). This English page is a condensed summary; the Chinese version is the complete, authoritative process.

Integrated upstream backport and historical provenance: [modification register](fork-modifications.en.md#web-jsonpath-upstream-backport-integrated-historical-candidate-evidence-756). The public maintenance gate and the section 6 authorization requirement (第 6 节「发布边界」, in the authoritative Chinese policy) continue to apply.

## 0. Current maintenance baseline and validation boundary

- Fork-carried head and parent gitlink: `a58c68ee595ac32c99b660b65b16762fcb8ab7fa` (2026-12-31, public-head equality; consumes public commits [#238](https://github.com/Pinvou/CodeWhale/pull/238) Clippy 1.101 workspace lint floor (FromStr for AgentMailMessageId, manual_range_patterns, unnecessary_box_pin), [#184](https://github.com/Pinvou/CodeWhale/pull/184) per-tool strict shaping alignment (source strict opt-out in purge_context, summary/spillover recovery hints pointing at the tool input schema/description, wire-level prepare_outbound_request and bare-ref repeat retrieval tests), [#218](https://github.com/Pinvou/CodeWhale/pull/218) skill/plugin tarball scanners and extraction bounded by effective PAX entry sizes, [#235](https://github.com/Pinvou/CodeWhale/pull/235) MiniMax official Messages route and ambient-env fallback alignment (both official `/anthropic` hosts treated as first-party, ambient MINIMAX_API_KEY resolved through env_for on official routes only, fail-closed exact-route matching), [#239](https://github.com/Pinvou/CodeWhale/pull/239) audited CodeWhale workspace lock updates (tiny_http 0.12.2, zbus/zbus_macros 5.19.2, zvariant 5.15.2, zvariant_utils 4.2.1 in CodeWhale's own `Cargo.lock`), and [#240](https://github.com/Pinvou/CodeWhale/pull/240) TUI runtime log writer fallback no longer logs through tracing, avoiding recursive logging)). This batch's own diff `feda321208`..`a58c68ee59` measures 16 files +1685/−374; it carries no parent manifest/dependency-graph topology change — only #239 refreshes five versions and checksums in CodeWhale's own `Cargo.lock` — and leaves both parent `Cargo.lock` files untouched. The prior 2026-12-24 posture (`feda321208`, consuming #215/#216/#217/#219/#222/#220/#213/#214/#221/#227/#183/#231/#228/#208) is recorded in the 2026-12-23/24 record in `docs/fork-modifications.md`, the 2026-12-17 posture (`a4ece58d9`, consuming #211/#210/#212/#203) in the 2026-12-17 record, and the earlier 2026-12-15 posture (`d9318226`, consuming #209) in the 2026-12-15b record.
- Measured history: 190 commits above upstream v0.9.12 `dcd4c200f`, 175 above r1 `1fafee7e2`; 186 carry DCO sign-offs. The unsigned commits are [Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107) `f27672935`, [Pinvou/CodeWhale#116](https://github.com/Pinvou/CodeWhale/pull/116) `e9a7f48da1`, [Pinvou/CodeWhale#157](https://github.com/Pinvou/CodeWhale/pull/157) `687358f7e` (the CodeWhale-side squash merge landed without a sign-off; the parent-side follow commit carries one), plus the [Pinvou/CodeWhale#126](https://github.com/Pinvou/CodeWhale/pull/126) squash `302187fa46` added in the 2026-12-15 batch — GitHub's API squash with a custom body does not append the sign-off trailer, and pinvou3-clean branch protection (4 required checks, no force-push) makes history repair impossible; the DCO gate runs on pull_request events only, so no public gate is affected. The sixteen Bing-lane commits and the #140/#188/#204/#209/#211/#210/#212/#203/#215/#216/#217/#219/#222/#220/#213/#214/#221/#227/#183/#231/#228/#208/#238/#184/#218/#235/#239/#240 squashes all carry sign-offs. Published maintenance history is preserved.
- Immutable `pinvou-v0.9.12-r3` remains at `61cb769be5b33abc64f64da4272f5b39a8b6c1fd`; r1 remains at `1fafee7e26b60a59457a43bce50c63aa2ad9dbaf`. The public verifier still requires maintenance-head equality and the frozen r3 tag; no predicate is relaxed.
- Measured drift: 721 files, +281848/-74843, net +207005; unique `fn forkguard_*` names 468 (the guard's own all-token grep measures 471; floor remains 64; this batch added and removed none). Earlier native Windows receipts retain their recorded commit boundaries; they do not prove execution on this integrated tree. Current parent CI and final integrated-tree review remain separate requirements.

- The public pre-upgrade rollback point is immutable tag `pinvou-v0.9.5-r13` at `f853f8f1566c57e6be40d5439a222a932aa79ef5`; local `backup/pre-v0.9.12-sync` at the same SHA is only a convenience ref.
- r1 is the protected consumable baseline. At each rN closure the parent gitlink, maintenance branch, and immutable tag resolve to the same commit.
- Transition exemption (from 2026-09-11): between two rN closures the parent gitlink may advance along `pinvou3-clean` ahead of the immutable tag. During the transition `scripts/verify-public-submodule.sh` asserts gitlink equals the public maintenance-branch head and the immutable tag stays pinned at its closure commit; the next rN closure cuts a fresh immutable tag at the merged head and restores three-way equality.
- Integration-pin window exemption (from 2026-10-04): while a parent-repo PR consumes upstream topics still under review, the gitlink may be temporarily pinned to the re-cut integration head `upstream/integration` (public maintenance-branch head + pending upstream topic commits — see the zh register's section-0 integration-pin row); inside the window the `verify-public-submodule.sh` "gitlink = maintenance-branch head" assertion is red by design (the `TRANSITION_BASELINE` mechanism cannot express this state, so the window is registered as deliberately red rather than switched off). Re-pushing the integration branch and re-pinning the gitlink must land in the same batch; after the upstream PRs merge, re-cut from the final merge result to restore.
- Keep four long-lived topics, three appended reduction topics, and three merged-into-maintenance topics:

  1. Host embedding and routing boundary
  2. Tool compatibility and command-execution safety
  3. Embedded context and Skill sources
  4. Automation and runtime lifecycle
  5. Session archive export (T5, appended)
  6. Swarm rate-limit governance (T6, appended)
  7. Compaction checkpoint role compatibility (T7, merged into the maintenance branch)
  8. Roster presentation of host profiles (T8, appended)
  9. Custom wire runtime route (T9, merged into the maintenance branch)
  10. Tachyon reasoning-effort dialect (T10, merged into the maintenance branch)

The exact commits and fingerprints are recorded in [`docs/fork-modifications.md`](fork-modifications.md).

## Rules

- Prefer the app bridge, bundle instructions/Skills, MCP/connectors/plugins, then an upstream contribution. Keep a fork patch only when the behavior must be atomic inside CodeWhale's Engine, SubAgent, Task, or Automation lifecycle.
- Product tool policy, UI, workspace selection, and business routing stay in `pinvou3-app`.
- The current maintenance head and drift are governed by section 0 of `docs/fork-modifications.md` (the 2026-11-10 round consumed the merged [Pinvou/CodeWhale#136](https://github.com/Pinvou/CodeWhale/pull/136)/[Pinvou/CodeWhale#142](https://github.com/Pinvou/CodeWhale/pull/142)/[Pinvou/CodeWhale#148](https://github.com/Pinvou/CodeWhale/pull/148)/[Pinvou/CodeWhale#150](https://github.com/Pinvou/CodeWhale/pull/150)/[Pinvou/CodeWhale#152](https://github.com/Pinvou/CodeWhale/pull/152) from the public maintenance branch without modifying the branch or moving fixed tags); the current round is governed by the section 0 registration. The historical [Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107) maintenance head `f27672935` measures `397 files, +53709/-21547` above upstream v0.9.12, net +32162; its `client.rs` +124/-5 relative to `480bebf61` retains same-model host route limits and two result-oriented regressions, filed under the existing T1 with no new topic.
- The soft drift limits remain 1,500 net added lines and 200 fork-distinct lines per file. The v0.9.12 r1 baseline is 94 files and `+5022/-944` (net 4,078), down from v0.9.5 r13 at 110 files and `+10895/-1195`. Newly touched files include equivalent Rust/rustdoc release-lint adjustments, review-requested result-level lifecycle and evaluation regressions, the API-search fallback reachability/error-guidance fix, removal of an obsolete upstream-comparison test helper, an exact runtime-contract budget ratchet for the official v0.9.12 plus Pinvou r1 model-visible schemas, a bounded macOS cold-build timeout, and overdue one-shot delivery; they add no fork behavior topic. The remaining excess is justified by Engine/Task-atomic steer, final-dispatch security, host prompt/profile/Skills ownership, Automation lifecycle behavior, and their safety tests. Upstreaming priority is generic steer and per-turn security first, Automation lifecycle second, parent migration to narrow re-export APIs followed by retirement of the 18-module compatibility facade, then replacement of prompt/profile/Skills ownership with stable host APIs.
- Fixups are squashed into their owning topic; no long-lived catch-up commit chains are maintained, and generic host configuration, routing, tools, Automation, and OAuth must remain within their owning boundary.
- A fork-distinct change must update the modification register and guard fingerprints, include a result-oriented `forkguard_*` test where applicable, and pass `./scripts/fork-guard.sh --fast`.
- For a large upstream refactor, clean re-fork from the release tag and re-express each surviving topic. Do not preserve merge-conflict batches as long-lived history.
- Candidate review branches may be pushed for a PR. Update the protected maintenance branch and create an immutable tag only after explicit authorization. The published tag, maintenance branch, and parent gitlink resolve to the same commit and must remain aligned.

## Required verification

```bash
./scripts/fork-guard.sh --fast
cargo check --manifest-path CodeWhale/Cargo.toml -p codewhale-tui --lib --locked
cargo test --manifest-path CodeWhale/Cargo.toml -p codewhale-tui --lib --locked \
  forkguard_ -- --test-threads=1
cargo test --manifest-path CodeWhale/Cargo.toml -p codewhale-tui --lib --locked \
  --features benchmark-eval-controls forkguard_benchmark_ -- --test-threads=1
cargo check --manifest-path pinvou3-app/src-tauri/Cargo.toml --locked
cargo check --manifest-path pinvou3-app/src-tauri/Cargo.toml --all-targets \
  --features benchmark-hooks --locked
cargo test --manifest-path pinvou3-app/src-tauri/Cargo.toml --lib --locked \
  -- --test-threads=1
python3 scripts/architecture-guard.py
```

Automated gates do not replace real-model, GUI, MCP/OAuth, and scheduled-task acceptance.
