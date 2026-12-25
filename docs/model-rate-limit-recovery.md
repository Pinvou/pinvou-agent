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
Native code conversations reload saved recovery rows when reopened. Until then,
the live view can show a recovery notice alongside its generic error card.
Content-free recovery receipts are retained with the local timing timeline;
the terminal event provides the end of cancelled or failed observations.
A transport interruption notice only describes automatic recovery. A user
can continue a turn from a checkpoint once the Engine has actually saved it.
Off-turn/background child observations persist in an independent `agent:<id>`
group with their operation identity. Anonymous `waiting` receipts (missing
`operation_id`) continue one existing same-`turn_id` anonymous pending candidate
with `entry.attempt <= receipt.attempt`, picked deterministically (highest
qualifying attempt then lowest sequence number), and only mint a fresh per-agent
`pinvou-anonymous-N` id when no continuation candidate exists and no
`cancelled`/`stopped` anonymous reopen identity applies; minting skips ids
already present in live pending entries or tombstones, and per-agent counters
are never reset within a forwarder's lifetime so closed card ids are never
re-minted (equal-attempt initial waits intentionally coalesce into one card).
Anonymous `cancelled`/`stopped` terminals remember their synthetic identity for
the same `(agent, turn_id)`; the next `waiting` with a strictly higher attempt
reuses that card identity (a new episode resetting to an earlier/equal attempt
still mints a fresh id). The remembered-identity map is bounded at 256 entries
like the pending map, and overflow evicts the smallest `(agent, turn)` key
rather than the oldest entry; entries are consumed on reuse. Because anonymous
receipts carry no operation id,
same-attempt coalescing and per-attempt selection are deterministic best-effort:
two concurrent same-turn anonymous operations share the attempt namespace, so
divergent terminals can close the shared/other slot and suppress a later
terminal of the other operation. Anonymous terminals match only same-`turn_id`
anonymous entries whose `attempt <= receipt.attempt` via the same selector: they
stamp the chosen entry's synthetic `operation_id` and remove only that entry. A
behind-attempt
terminal with only ahead candidates and any unmatched anonymous terminal are
suppressed — neither published live nor written to the timeline — because
`upsertRecoveryNotice` matches cards strictly by `(agent_id, operation_id)`
while every forwarder anonymous card carries a synthetic `operation_id` (an
unstamped non-`recovered` terminal would open a new orphan card and row, and an
unstamped `recovered` would still append an orphan timeline row). Named
terminals always pass through with their `operation_id`. Concurrent operations
on one child are tracked separately; `turn_id: None` receipts only match other
`turn_id: None` entries, so producers omitting `turn_id` share that scope.
Tombstones are bounded and operation-scoped, and apply to named `recovered` and
`interrupted` receipts and named worker-terminal settlement (anonymous
synthetic ids are never tombstoned). `interrupted` is
round-final in pinned CodeWhale: on non-429 budget exhaustion the cached
`OperationRecovery` budget (`started`/`attempts`) is monotonic and immediately
re-exhausts on the outer subagent retry with `QuotaWindow` before any new HTTP
attempt or `waiting` (`llm_client/mod.rs:1212-1244`, `client.rs:5221-5253`,
`client.rs:5526-5535`), and the other `interrupted` sites carry
`RateLimited`/`QuotaWindow` errors the
outer loop aborts on. `cancelled` and `stopped` remove the live entry without
tombstoning it because active-timeout and transport-stop paths can genuinely
reopen the same `operation_id` with remaining budget, and anonymous terminals
never create tombstones. Tombstoned operations ignore late waiting admissions
without blocking later operations on the same agent, and pending-cap overflow
settles evicted entries to `stopped` (published before the new `waiting`)
rather than leaking live cards. Typed child terminal events settle
live waiting notices without waiting for the parent turn to end. Live notices
are emitted before durable timeline rows are serialized by one ordered
background writer, which is flushed under a bounded timeout before
`assistant_done`/`chat:done` on foreground completion and stream close.
Reclaim's `flush_session_recovery_writers_bounded` awaits writer-completion
watch signals (normally from writers already draining after abort/Drop or
teardown closed their senders) under one shared bounded budget; it sends no
`Flush` command to a still-open straggler writer, so a live straggler consumes
the full budget, after which reclaim logs the timeout and proceeds best-effort
to `finish_turn`/`assistant_done`/`chat:done`. Abort/Drop closes the sender
inline and joins on a detached teardown thread. Foreground completion does not
dismiss a still-waiting detached child. The live notice is retained while the
client's session items stay in memory. A fresh Web connection or an evicted
session buffer can lose the live notice while the child keeps running.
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
