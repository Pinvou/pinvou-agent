# Pinvou CodeWhale Fork Policy

> Updated: 2026-12-11. The parent follows the published CodeWhale maintenance head under the existing transition policy and additionally carries the 2026-12 fork-side Bing search hardening batch (pinned to the [CodeWhale #192](https://github.com/Pinvou/CodeWhale/pull/192) branch head `7ae1f6545df0cf21d35d09418a39106344561453`, 16 DCO-signed commits including the two review rounds, rebased by this PR onto the current public maintenance head `8f6cdac70f`; the gitlink = public maintenance-branch head transition contract resumes once that batch merges to `pinvou3-clean` through its CodeWhale-side PR). The earlier 2026-11-28 alignment advanced public maintenance to 44142616aa on the 2026-11 batch baseline cc2adf8ef9 through 7 merged commits (web Node floor aligned to the lint toolchain #172, fork note carried into the Indonesian guide #173, MSRV comment and advisory waivers aligned with the lock #174, TUI k3.1 ceiling row matched case-insensitively #175, empty-object schema for schema-less MCP tools restored on every lane #177, local default test stack aligned with CI's 16 MiB floor #178, tool cancellation preserved in host events #180); the parent aligns through the strict public-maintenance-head gate. The 2026-12-10 alignment advanced to 75b08f7e43 along 7 commits above cf38ab2c8 (source pinvou-agent#971); on 2026-12-11 the parent consumes CodeWhale#205 (the serde_json 1.0.157 security backport), CodeWhale#207 (Windows owned-credentials dir-open retry) and CodeWhale#206 (Windows credentials-dir DACL retry gated on a verified current-user owner), advancing to 8f6cdac70f (riding parent PR pinvou-agent#973).
> Canonical Chinese policy: [`docs/fork-policy.md`](fork-policy.md). This English page is a condensed summary; the Chinese version is the complete, authoritative process.

Integrated upstream backport and historical provenance: [modification register](fork-modifications.en.md#web-jsonpath-upstream-backport-integrated-historical-candidate-evidence-756). The public maintenance gate and the section 6 authorization requirement (第 6 节「发布边界」, in the authoritative Chinese policy) continue to apply.

## 0. Current maintenance baseline and validation boundary

- Fork-carried head and parent gitlink: `7ae1f6545df0cf21d35d09418a39106344561453` (2026-12-11). On top of the 2026-12-11 public maintenance head `8f6cdac70f52ca1f918f311bc4996dd05cdc8f93` (advancing the 2026-12-10 head `75b08f7e4379652b4b862ff7e40767ba082ccf15` by three signed commits: [CodeWhale #205](https://github.com/Pinvou/CodeWhale/pull/205), backporting the published serde_json 1.0.157 into the fork's root lockfile; [#207](https://github.com/Pinvou/CodeWhale/pull/207), retrying the Windows owned-credentials dir open under transient AV locks; [#206](https://github.com/Pinvou/CodeWhale/pull/206), retrying the Windows credentials-dir open with DACL rights only and re-applying the protected ACL only after verifying the current user owns the directory; riding parent PR [pinvou-agent#973](https://github.com/Pinvou/pinvou-agent/pull/973)), sixteen DCO-signed fork-carried commits are added (the Bing search hardening batch and its two review rounds, registered with this parent PR, see [CodeWhale #192](https://github.com/Pinvou/CodeWhale/pull/192); the gitlink = public maintenance-branch head transition contract resumes once the batch merges to `pinvou3-clean` through its CodeWhale-side PR). Earlier batches remain ancestors. The parent consumes published commits only; it does not advance the maintenance branch or move tags.
- Measured history: 161 commits above upstream v0.9.12 `dcd4c200f`, 146 above r1 `1fafee7e2`; 158 carry DCO sign-offs. The unsigned commits remain [Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107) `f27672935`, [Pinvou/CodeWhale#116](https://github.com/Pinvou/CodeWhale/pull/116) `e9a7f48da1` and [Pinvou/CodeWhale#157](https://github.com/Pinvou/CodeWhale/pull/157) `687358f7e` (the CodeWhale-side squash merge landed without a sign-off; the parent-side follow commit carries one); all 21 commits of the 2026-11-24 batch, the seven of the 2026-11-28 batch, the six of the 2026-12-06 batch, the 2026-12-08 compat-host fix, the seven of the 2026-12-10 batch, the consumed commits of 2026-12-11 and the sixteen fork-carried Bing hardening commits carry sign-offs, so the unsigned set is unchanged; the unsigned set can no longer be claimed as bounded by the historical two. Published maintenance history is preserved.
- Immutable `pinvou-v0.9.12-r3` remains at `61cb769be5b33abc64f64da4272f5b39a8b6c1fd`; r1 remains at `1fafee7e26b60a59457a43bce50c63aa2ad9dbaf`. The public verifier still requires maintenance-head equality and the frozen r3 tag; no predicate is relaxed.
- Measured drift: 635 files, +187914/-51389, net +136525; 395 distinct `forkguard_*` names (floor remains 64). Earlier native Windows receipts retain their recorded commit boundaries; they do not prove execution on this integrated tree. Current parent CI and final integrated-tree review remain separate requirements.

- The public pre-upgrade rollback point is immutable tag `pinvou-v0.9.5-r13` at `f853f8f1566c57e6be40d5439a222a932aa79ef5`; local `backup/pre-v0.9.12-sync` at the same SHA is only a convenience ref.
- r1 is the protected consumable baseline. At each rN closure the parent gitlink, maintenance branch, and immutable tag resolve to the same commit.
- Transition exemption (from 2026-09-11): between two rN closures the parent gitlink may advance along `pinvou3-clean` ahead of the immutable tag. During the transition `scripts/verify-public-submodule.sh` asserts gitlink equals the public maintenance-branch head and the immutable tag stays pinned at its closure commit; the next rN closure cuts a fresh immutable tag at the merged head and restores three-way equality.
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
