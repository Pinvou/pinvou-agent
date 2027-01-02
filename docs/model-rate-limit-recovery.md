# Model rate-limit recovery

Native Engine model calls use a separate HTTP 429 recovery policy. These are
initial engineering defaults, not a claim that providers recover within ten
minutes. Ordinary network/5xx retries retain their existing configuration.

| Setting | Default | Meaning |
| --- | --- | --- |
| `max_attempts` | 20 | Total wire attempts, including the first, per logical operation |
| `recovery_budget_secs` | 600 | Active recovery window starting at the first refusal |
| `initial_delay_secs` | 5 | First exponential backoff base |
| `max_delay_secs` | 60 | Local exponential base ceiling; server minima may exceed it |

Backoff doubles and uses equal jitter between 50% and 100% of the local base.
When the provider supplies a nonzero retry minimum, take the greater of that minimum
and the jittered local delay, then add half of the jittered local delay.
`Retry-After` accepts numeric seconds and an HTTP-date. Known structured retry
and reset fields are read before the diagnostic body is summarized. A hint that
does not fit the remaining budget parks the operation immediately; it is never
shortened to 60 seconds. A provider that is generating normally is not timed
out by the 429 budget. Existing header, stream-idle and generation controls
still apply; backoff does not consume their active-work allowance.

Pinvou settings expose `model_rate_limit_retry` in `~/.pinvou3/settings.json`:

```json
{
  "model_rate_limit_retry": {
    "max_attempts": 20,
    "recovery_budget_secs": 600,
    "initial_delay_secs": 5,
    "max_delay_secs": 60
  }
}
```

Policy changes apply to newly created clients; restart the application after
editing this setting. Existing settings use the defaults. Attempts must be 1–1000, the budget
1–86400 seconds, and delays must satisfy `1 <= initial <= max <= 86400`.

When this optional settings-file policy is malformed or violates its limits,
loading logs a warning without the supplied value and uses the four defaults
above for the whole policy. Other valid known settings remain available and can
be saved normally. A successful settings write, including automatic normalization,
replaces the invalid policy with these valid defaults. Direct configuration
decoding and desktop/web settings input validation retain their strict
contracts; the fallback applies only when loading the settings file.

Standalone CodeWhale uses the same fields under `[retry.rate_limit]`.
`retry.enabled = false` still disables automatic transport retries.

Transient throttling retries; explicit account/billing failures and invalid
parameters require user action. Known quota windows preserve the checkpoint
without short retries. In particular, DashScope's `insufficient_quota` on its
official endpoint is not globally interpreted as exhausted billing credit;
OpenAI's explicit quota classification remains intact. MiniMax and Zhipu
numeric error envelopes are classified on their own provider surfaces,
including successful HTTP JSON envelopes carrying a logical error. Unknown
429s use the bounded transient policy.

Within the process, independent clients in the same quota scope share cooldown,
request admission and a recovery-episode attempt ceiling. The scope normally
depends on the endpoint, effective credential, and account/project headers.
Eligible stored OAuth credentials on the default Codex endpoint use a known
account identity instead of the bearer, so refreshing that bearer preserves the
cooldown. Custom endpoints and explicit credential, authority or account overrides
retain credential-specific scopes. All models in one scope share its quota.
Admission starts at the effective provider concurrency limit, which defaults to
3 for Z.ai and 16 without an
effective provider limit. Refusals halve it, and three successful admissions
restore one slot. Existing child launch
scheduling reuses the same dynamic semaphore primitive. A successful HTTP
response ends the shared refusal episode; each logical operation retains its
own recovery budget, and the separate success streak still restores capacity
gradually. HTTP request slots are
released during backoff. Child wrappers do not restart an exhausted 429 budget.
Actual provider recovery waits do not consume the turn wall-clock budget while
all participating work is waiting. Normal requests, generation, tools, and
ordinary network waits still consume that budget.

Provider minimum deadlines persist under `~/.pinvou3/rate-limit-recovery/`,
keyed by a digest of the quota scope, without credentials or request content.
New provider deadlines go into the Pinvou directory after upgrading from the
previous `~/.codewhale/rate-limit-recovery/` location.
If the client cannot preserve a provider deadline, it stops automatic retries and
reports the local storage error. Reset persistence does not start tasks. Pinvou's current interactive task policy
uses user-driven continuation after an interrupted checkpoint; it does not
schedule automatic continuation. Cancellation drops the HTTP/backoff future,
and late foreground receipts are checked against the current turn. Completed
tool results stay in the transcript and logical-call idempotency identity stays
stable across retries. Mid-stream recovery continues to use the existing stream
recovery contract. Dedicated vision calls reuse native quota admission and the configured policy;
matching routes keep their frozen context headers, while a different vision
endpoint never inherits them. Tool-owned auxiliary calls keep their existing
tool error/deadline contract when recovery stops; they do not replay preceding
tools. Auto request-preview classifiers retain their
existing isolated cache/admission/connection-health and foreground-banner
contract; they use the same bounded refusal classification and server-minimum
policy without changing foreground quota state.

External ACP agents retain their own retry policy; the host
does not resend their prompts.

The desktop/web bridges and native code conversations show localized waiting
and interrupted notices with the attempt count. When a notice is created or
derived from stored history, it shows the attempt/reset time if it is in the
future. Missing, invalid, or elapsed timestamps use the localized unknown time.
Native code conversations preserve live child `waiting` notices on reload
regardless of turn liveness, while live foreground candidates are
liveness-gated exactly like persisted rows; the reload materializes unclosed
saved foreground `waiting` rows only for live turns (or, on the quiet-lane
branch only, conservatively when the pending-input registry read fails after a
retry — once live events were observed during the load, an observed terminal
reconciles the lane to idle and no wait is materialized); idle or closed turns
never resurrect them, and persisted child groups stay out of foreground turns. Classic desktop/web lanes preserve cached live waiting
notices across cached restore only when the authoritative timeline leaves them
open, and their cold reopen reconstructs unclosed persisted foreground
`waiting` rows from the timing log (closed rows stay dropped; child-only rows
are not reconstructed there). Edit rollback restores the prior transcript items
in place without duplicating user or assistant bubbles or leaving optimistic
streaming items.
Notice identity and closure share one operation/lineage model: receipts with an
`operation_id` close or update only their own operation (with narrow
single-lineage cross-form transitions during wire identity changes, including
attempt N to N+1, and an op-less terminal never closes an op-bearing wait or
creates a phantom terminal bubble beside it). Cached notice closure resolves
local `ui_*` turn ids against backend `turn_*` timeline ids by compatible
lineage (same agent/max-attempts and inner turn when present) when the filter
turn is unknown to the timeline; open waiting candidates are preferred and
ambiguous open candidates fail open instead of hiding an active wait, while a
unique closed candidate (or an all-closed tie) stays closed. Disk timeline rows
can lag live receipts, so unrecorded `operation_id` child waits stay open on
fail-open checks, while foreground waits close once their owning turn finishes
even if the receipt row itself was not persisted. An anonymous op-less
foreground terminal arriving beside a still-open op-bearing wait is ignored on
both live and hydrated lanes instead of rendering a second interrupted bubble. `recovered` and `interrupted` are
episode-final: an equal/lower-attempt `stopped` or `cancelled` row neither
replaces them nor unlocks a later reopen. `cancelled` and `stopped`
observations reopen on a strictly newer attempt; after
`model_recovery_terminal` a new child waiting observation may reopen on an
equal or newer attempt, and the agent tombstone clears only when that waiting
is accepted. Untagged fallback ties fail closed when every tied candidate is
already closed. Foreground `waiting` bubbles deduplicate per owning turn and
lineage (preferring the newer attempt/deadline), and terminal turn completion
hides non-waiting foreground bubbles in both live and reloaded native lanes so
presentation comes from one surface.
On the DeepSeek conversation surface, the projection that pairs timing-log
receipts with turns lets a foreground terminal receipt replace a waiting one in
both arrival orders regardless of attempt direction — intentionally unlike the
analyzer's attempt monotonicity, which refuses an attempt-regressing
non-waiting receipt. A typed `rate_limit` error hides the op-less legacy
interrupted card beside it only when the typed error itself carries no
`operation_id`; an op-bearing typed error keeps beside-cards whose
`operation_id` differs from its own (op-less cards included), while child
notices (`agent_id` 0 included) stay visible. Records assembled only from local rows carry a local-only marker: they
stay eligible for unpaired turns while hydrated records cannot fill them, and
the local-only surplus is dropped once hydrated complete records fill every
turn.
Content-free recovery receipts are retained with the local timing timeline;
the terminal event provides the end of cancelled or failed observations.
A transport interruption notice only describes automatic recovery. A user
can continue a turn from a checkpoint once the Engine has actually saved it.
Off-turn/background child observations persist in an independent `agent:<id>`
group with their operation identity (missing operation ids get a best-effort
synthetic id reused only for a unique same-turn candidate, otherwise minted
fresh per agent; unmatched anonymous terminals pass through with no
`operation_id` and close via the normal anonymous notice match). Concurrent
operations on one child are tracked separately. On the Rust forwarder side,
tombstones are bounded and operation-scoped, and apply only to
`recovered`/`interrupted` receipts and worker-terminal settlement —
`cancelled`/`stopped` receipts remove the live entry without tombstoning it, so
a reopened `waiting` on the same operation is admitted there. Forwarder
tombstones ignore late waiting replays without blocking later operations on the
same agent, and pending-cap overflow settles evicted entries to `stopped` rather
than leaking live cards. The frontend timing-timeline analyzer described above
receives no tombstone input from the forwarder; its agent-closed set
(`closedAgents`) is derived internally from the receipts it observes, and it
applies its receipt-state monotonicity rules to those rows. Typed child terminal events
settle live waiting notices without waiting for the parent turn to end. Live
notices are emitted before durable timeline rows are serialized by one ordered
background writer, which is flushed under a bounded timeout before
`assistant_done`/`chat:done` on foreground completion, stream close, and reclaim
(abort/Drop closes the sender inline and joins on a detached teardown thread).
Foreground completion does not dismiss a
still-waiting detached child. The live notice is retained
while the client's session items stay in memory. A fresh Web connection or an
evicted session buffer can lose the live notice while the child keeps running.
The saved child groups remain in the timing log and do not create foreground
turns or attach a child receipt to a later turn.
Operational tuning should use recovery percentiles together with exhausted and
cancelled observations, rather than success-only averages. Known provider-code
classification, attempt counts, delay and stop/recovery state should be used
without collecting prompts, tool arguments or credentials.

Public provider references:

- [DeepSeek error codes](https://api-docs.deepseek.com/quick_start/error_codes)
- [DeepSeek rate limits](https://api-docs.deepseek.com/quick_start/rate_limit)
- [MiniMax China error codes](https://platform.minimax.cn/docs/api-reference/errorcode)
- [MiniMax M-Plan quota windows](https://platform.minimax.cn/docs/m-plan/faq)
- [Zhipu error codes](https://docs.bigmodel.cn/cn/api/api-code)
- [Ark burst handling](https://docs.volcengine.com/docs/ark/traffic-burst-handling-best-practices?lang=zh)

These references describe provider limits and recovery signals. They do not
establish a universal ten-minute recovery percentile.
