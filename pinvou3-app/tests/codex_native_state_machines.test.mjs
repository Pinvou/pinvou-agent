#!/usr/bin/env node
// Behavior tests for the exported native-Code state machines (PR #940 round 9):
//   - code-native-lane.js restoreBusyFromPendingQuery (pending-query busy
//     acceptance: restore / keep-busy / stale-sample / idle-clear arms),
//   - code-native-lane.js refreshNativeTurnTimeline (epoch/token acceptance
//     discipline and the exact visible-field update on acceptance),
//   - code-native-lane.js resolveNativeHydrationSnapshot (adopt vs reread vs
//     skip/abort precedence),
//   - native-session-handoff.js resolveNativeModelRef (controls/handoff/draft
//     precedence incl. the documented dormant null-modelRef controls arm) and
//     persistNativeSessionModelRef (LOCAL_CONFIG write round-trip),
//   - runtimeNoticeState.js runtimeOperationFor (agent → operation mapping).
// Unlike the string re-pins these functions had before, every case drives the
// REAL exported functions with concrete fixtures and asserts exact outputs, so
// dropping any guard or flipping a precedence arm turns a specific case red.
//
// Harness mirrors code_native_lane.test.mjs: copy the module graph into a temp
// dir, mark it ESM, import via pathToFileURL (the lane module graph is
// node-safe; no browser-only dependency is touched here).
import assert from 'node:assert/strict';
import { cpSync, copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.join(here, '..');
const temp = mkdtempSync(path.join(tmpdir(), 'pinvou3-codex-native-state-'));
mkdirSync(path.join(temp, 'features', 'conversation'), { recursive: true });
mkdirSync(path.join(temp, 'features', 'codex'), { recursive: true });
mkdirSync(path.join(temp, 'features', 'multiagent'), { recursive: true });
mkdirSync(path.join(temp, 'shared'), { recursive: true });
writeFileSync(path.join(temp, 'package.json'), '{"type":"module"}\n');
for (const file of ['conversation-model.js', 'deepseek-conversation.js', 'model-recovery.js']) {
  copyFileSync(path.join(root, 'src', 'features', 'conversation', file), path.join(temp, 'features', 'conversation', file));
}
for (const file of ['code-native-lane.js', 'native-session-handoff.js', 'runtimeNoticeState.js']) {
  copyFileSync(path.join(root, 'src', 'features', 'codex', file), path.join(temp, 'features', 'codex', file));
}
copyFileSync(path.join(root, 'src', 'features', 'multiagent', 'spawn-aggregation.mjs'), path.join(temp, 'features', 'multiagent', 'spawn-aggregation.mjs'));
copyFileSync(path.join(root, 'src', 'shared', 'internal-message.mjs'), path.join(temp, 'shared', 'internal-message.mjs'));
copyFileSync(path.join(root, 'src', 'shared', 'shell-tools.mjs'), path.join(temp, 'shared', 'shell-tools.mjs'));
copyFileSync(path.join(root, 'src', 'shared', 'path-utils.js'), path.join(temp, 'shared', 'path-utils.js'));
copyFileSync(path.join(root, 'src', 'shared', 'i18n.js'), path.join(temp, 'shared', 'i18n.js'));
cpSync(path.join(root, 'src', 'shared', 'i18n'), path.join(temp, 'shared', 'i18n'), { recursive: true });

try {
  const {
    createNativeLane,
    refreshNativeTurnTimeline,
    resolveNativeHydrationSnapshot,
    restoreBusyFromPendingQuery,
  } = await import(pathToFileURL(path.join(temp, 'features', 'codex', 'code-native-lane.js')).href);
  const {
    persistNativeSessionModelRef,
    resolveNativeModelRef,
  } = await import(pathToFileURL(path.join(temp, 'features', 'codex', 'native-session-handoff.js')).href);
  const { runtimeOperationFor } = await import(pathToFileURL(path.join(temp, 'features', 'codex', 'runtimeNoticeState.js')).href);

  // ---- 1. restoreBusyFromPendingQuery ------------------------------------
  // The pending-query busy snapshot is accepted per state version
  // (timelineReadEpoch): a same-version busy= sample restores session-level
  // busy on the query-restored channel (busyRestored=true), a sender-owned
  // busy is never re-flagged, and a same-version explicit idle is the
  // authoritative statement that clears a previously query-restored busy.
  {
    // restore: fresh sample on an idle lane restores busy on the query channel.
    const lane = createNativeLane();
    lane.timelineReadEpoch = 3;
    assert.equal(restoreBusyFromPendingQuery(lane, { busy: true }, 3), true, 'fresh busy sample restores');
    assert.equal(lane.busy, true);
    assert.equal(lane.busyRestored, true, 'query-restored busy carries the restoredBusy flag, not the sender channel');
    assert.deepEqual(
      { active: lane.thinking.active, phase: lane.thinking.phase, toolName: lane.thinking.toolName },
      { active: true, phase: 'thinking', toolName: null },
      'restored busy opens the thinking indicator without a tool',
    );
    assert.equal(Number.isFinite(lane.thinking.startedAt) && lane.thinking.startedAt > 0, true);

    // keep-busy: an already-active thinking indicator is preserved verbatim.
    const thinkingLane = createNativeLane();
    thinkingLane.timelineReadEpoch = 3;
    thinkingLane.thinking = { active: true, startedAt: 12345, phase: 'thinking', toolName: 'shell' };
    assert.equal(restoreBusyFromPendingQuery(thinkingLane, { busy: true }, 3), true);
    assert.deepEqual(thinkingLane.thinking, { active: true, startedAt: 12345, phase: 'thinking', toolName: 'shell' },
      'an active thinking indicator keeps its own startedAt/toolName');

    // ...but an inactive one is (re)opened by the restore.
    const inactiveLane = createNativeLane();
    inactiveLane.timelineReadEpoch = 3;
    inactiveLane.thinking = { active: false, startedAt: 1, phase: 'thinking', toolName: 'shell' };
    assert.equal(restoreBusyFromPendingQuery(inactiveLane, { busy: true }, 3), true);
    assert.equal(inactiveLane.thinking.active, true);
    assert.equal(inactiveLane.thinking.toolName, null, 'the reopened indicator has no tool attribution');

    // supersede: the sender channel's busy (busyRestored=false) is not
    // rewritten into a query-restored busy by the late query.
    const senderLane = createNativeLane();
    senderLane.timelineReadEpoch = 3;
    senderLane.busy = true;
    senderLane.busyRestored = false;
    assert.equal(restoreBusyFromPendingQuery(senderLane, { busy: true }, 3), false, 'late query never owns a sender busy');
    assert.equal(senderLane.busy, true);
    assert.equal(senderLane.busyRestored, false, 'the busy source flag must stay on the sender channel');
    assert.equal(senderLane.thinking, null);

    // stale busy sample: epoch moved since the query fired → rejected wholesale.
    const staleLane = createNativeLane();
    staleLane.timelineReadEpoch = 4;
    assert.equal(restoreBusyFromPendingQuery(staleLane, { busy: true }, 3), false, 'stale busy sample rejected');
    assert.equal(staleLane.busy, false);
    assert.equal(staleLane.busyRestored, false);
    assert.equal(staleLane.thinking, null);

    // idle clear: same-version explicit idle clears the query-restored busy.
    const clearedLane = createNativeLane();
    clearedLane.timelineReadEpoch = 2;
    clearedLane.busy = true;
    clearedLane.busyRestored = true;
    clearedLane.thinking = { active: true, startedAt: 9, phase: 'thinking', toolName: null };
    assert.equal(restoreBusyFromPendingQuery(clearedLane, { busy: false }, 2), false,
      'the idle-clear path reports false; the lane fields carry the state');
    assert.equal(clearedLane.busy, false);
    assert.equal(clearedLane.busyRestored, false, 'the restored channel is closed so nothing re-arms it');
    assert.equal(clearedLane.thinking, null);

    // stale idle sample: epoch moved → still an expired snapshot, busy survives.
    const staleIdleLane = createNativeLane();
    staleIdleLane.timelineReadEpoch = 2;
    staleIdleLane.busy = true;
    staleIdleLane.busyRestored = true;
    assert.equal(restoreBusyFromPendingQuery(staleIdleLane, { busy: false }, 1), false);
    assert.equal(staleIdleLane.busy, true, 'a moved-on idle sample must not clear the restored busy');
    assert.equal(staleIdleLane.busyRestored, true);

    // idle does not clear the sender channel: a just-sent turn may not be in
    // the backend's busy ledger yet; only terminal events own that clear.
    const senderIdleLane = createNativeLane();
    senderIdleLane.timelineReadEpoch = 2;
    senderIdleLane.busy = true;
    senderIdleLane.busyRestored = false;
    senderIdleLane.thinking = { active: true, startedAt: 7, phase: 'thinking', toolName: null };
    assert.equal(restoreBusyFromPendingQuery(senderIdleLane, { busy: false }, 2), false);
    assert.equal(senderIdleLane.busy, true, 'sender busy survives a harmless false-negative sample');
    assert.equal(senderIdleLane.busyRestored, false);
    assert.deepEqual(senderIdleLane.thinking, { active: true, startedAt: 7, phase: 'thinking', toolName: null });

    // missing pending state is a no-op.
    const absentLane = createNativeLane();
    absentLane.timelineReadEpoch = 2;
    absentLane.busy = true;
    absentLane.busyRestored = true;
    assert.equal(restoreBusyFromPendingQuery(absentLane, null, 2), false);
    assert.equal(absentLane.busy, true);
    assert.equal(absentLane.busyRestored, true);
  }

  // ---- 2. refreshNativeTurnTimeline ---------------------------------------
  // Completion-driven refresh: the authoritative read is accepted only while
  // the lane is still owned, no newer read superseded the token, no turn
  // lifecycle event advanced the epoch, the local anchor is unchanged, the
  // authoritative snapshot is non-empty and covers the current turn (never
  // regressing a local terminal), and it is not missing a terminal for a
  // start it still lists. On acceptance the visible fields are replaced
  // exactly (fresh copies, local user_error preserved) and the epoch bumps.
  {
    const startEvent = (turnId, timestamp) => ({ event: 'user_start', turn_id: turnId, timestamp });
    const doneEvent = (turnId, timestamp, extra = {}) => ({ event: 'assistant_done', turn_id: turnId, timestamp, ...extra });

    // acceptance: exact visible fields + epoch/token bumps + fresh copies.
    const lane = createNativeLane();
    lane.timelineReadEpoch = 1;
    lane.timeline = [startEvent('t1', 10), doneEvent('t1', 20, { user_error: 'boom' })];
    const authoritative = [
      startEvent('t1', 10),
      doneEvent('t1', 20, { status: 'Completed', output: 'final' }),
    ];
    assert.equal(await refreshNativeTurnTimeline(lane, async () => authoritative, () => true), true);
    assert.deepEqual(lane.timeline, [
      startEvent('t1', 10),
      { event: 'assistant_done', turn_id: 't1', timestamp: 20, status: 'Completed', output: 'final', user_error: 'boom' },
    ], 'acceptance replaces the timeline exactly, preserving the local user_error');
    assert.equal(lane.timelineReadEpoch, 2, 'acceptance bumps the epoch by exactly one');
    assert.equal(lane.timelineReadToken, 1);
    assert.equal(lane.timeline[0] !== authoritative[0], true, 'accepted events are fresh copies, not authoritative references');

    // authoritative's own user_error wins over the preserved local one.
    const winnerLane = createNativeLane();
    winnerLane.timelineReadEpoch = 1;
    winnerLane.timeline = [startEvent('t1', 10), doneEvent('t1', 20, { user_error: 'boom' })];
    const freshError = [startEvent('t1', 10), doneEvent('t1', 20, { status: 'Failed', user_error: 'fresh' })];
    assert.equal(await refreshNativeTurnTimeline(winnerLane, async () => freshError, () => true), true);
    assert.equal(winnerLane.timeline[1].user_error, 'fresh', 'a present authoritative user_error is not overwritten');

    // regression guard: authoritative lacks the in-flight turn, so the local
    // terminal of the last start would regress — rejected, lane untouched.
    const inFlightLane = createNativeLane();
    inFlightLane.timelineReadEpoch = 1;
    inFlightLane.timeline = [startEvent('t1', 10), doneEvent('t1', 20)];
    const inFlightAuthoritative = [startEvent('t2', 30)];
    assert.equal(
      await refreshNativeTurnTimeline(inFlightLane, async () => inFlightAuthoritative, () => true),
      false,
      'an authoritative snapshot missing the in-flight turn must not regress the local terminal',
    );
    assert.deepEqual(inFlightLane.timeline, [startEvent('t1', 10), doneEvent('t1', 20)], 'local terminal kept');
    assert.equal(inFlightLane.timelineReadEpoch, 1, 'rejection does not bump the epoch');

    // mid-write snapshot: authoritative still lists an old start whose
    // terminal already landed locally — rejected so the done is not dropped.
    const midWriteLane = createNativeLane();
    midWriteLane.timelineReadEpoch = 1;
    midWriteLane.timeline = [
      startEvent('t1', 10), doneEvent('t1', 20),
      startEvent('t2', 25), doneEvent('t2', 30),
      startEvent('t3', 35), doneEvent('t3', 40),
    ];
    const midWriteAuthoritative = [startEvent('t1', 10), startEvent('t2', 25), doneEvent('t2', 30), startEvent('t3', 35), doneEvent('t3', 40)];
    assert.equal(
      await refreshNativeTurnTimeline(midWriteLane, async () => midWriteAuthoritative, () => true),
      false,
      'a snapshot missing a terminal for a start it lists is rejected',
    );
    assert.deepEqual(midWriteLane.timeline, [
      startEvent('t1', 10), doneEvent('t1', 20),
      startEvent('t2', 25), doneEvent('t2', 30),
      startEvent('t3', 35), doneEvent('t3', 40),
    ]);
    assert.equal(midWriteLane.timelineReadEpoch, 1);

    // stale epoch: a turn lifecycle event lands during the read (epoch bump) —
    // the sample is expired and the event channel keeps its bump.
    const epochLane = createNativeLane();
    epochLane.timelineReadEpoch = 5;
    epochLane.timeline = [startEvent('t1', 10), doneEvent('t1', 20)];
    assert.equal(
      await refreshNativeTurnTimeline(epochLane, async () => {
        epochLane.timelineReadEpoch = 6;
        return [startEvent('t1', 10), doneEvent('t1', 20)];
      }, () => true),
      false,
      'an epoch advanced during the read rejects the sample',
    );
    assert.deepEqual(epochLane.timeline, [startEvent('t1', 10), doneEvent('t1', 20)]);
    assert.equal(epochLane.timelineReadEpoch, 6, 'the lifecycle event keeps its epoch bump');

    // superseded token: a newer read started while this one was in flight.
    const tokenLane = createNativeLane();
    tokenLane.timelineReadEpoch = 1;
    tokenLane.timeline = [startEvent('t1', 10), doneEvent('t1', 20)];
    assert.equal(
      await refreshNativeTurnTimeline(tokenLane, async () => {
        tokenLane.timelineReadToken = 99;
        return [startEvent('t1', 10), doneEvent('t1', 20)];
      }, () => true),
      false,
      'a token superseded mid-read rejects the sample',
    );
    assert.deepEqual(tokenLane.timeline, [startEvent('t1', 10), doneEvent('t1', 20)]);
    assert.equal(tokenLane.timelineReadEpoch, 1);

    // lane ownership lost (session switched away) → discard.
    const unownedLane = createNativeLane();
    unownedLane.timelineReadEpoch = 1;
    unownedLane.timeline = [startEvent('t1', 10), doneEvent('t1', 20)];
    assert.equal(
      await refreshNativeTurnTimeline(unownedLane, async () => [startEvent('t1', 10), doneEvent('t1', 20)], () => false),
      false,
      'a read for a lane the caller no longer owns is discarded',
    );
    assert.deepEqual(unownedLane.timeline, [startEvent('t1', 10), doneEvent('t1', 20)]);

    // empty and non-array authoritative reads are rejected.
    const emptyLane = createNativeLane();
    emptyLane.timelineReadEpoch = 1;
    emptyLane.timeline = [startEvent('t1', 10), doneEvent('t1', 20)];
    assert.equal(await refreshNativeTurnTimeline(emptyLane, async () => [], () => true), false, 'empty authoritative read rejected');
    assert.equal(await refreshNativeTurnTimeline(emptyLane, async () => null, () => true), false, 'non-array authoritative read rejected');
    assert.deepEqual(emptyLane.timeline, [startEvent('t1', 10), doneEvent('t1', 20)]);
    assert.equal(emptyLane.timelineReadEpoch, 1);

    // authoritative predates the local terminal by more than the 5s skew
    // budget → it cannot be newer than what the lane already shows.
    const skewLane = createNativeLane();
    skewLane.timelineReadEpoch = 1;
    skewLane.timeline = [startEvent('t1', 100000), doneEvent('t1', 100000)];
    assert.equal(
      await refreshNativeTurnTimeline(skewLane, async () => [startEvent('t1', 90000), doneEvent('t1', 90000)], () => true),
      false,
      'a completion older than the local one by >5s is rejected',
    );
    assert.deepEqual(skewLane.timeline, [startEvent('t1', 100000), doneEvent('t1', 100000)]);

    // local anchor changed during the read (chat:turn_started landed) → the
    // event channel owns the new start; the read is discarded.
    const anchorLane = createNativeLane();
    anchorLane.timelineReadEpoch = 1;
    anchorLane.timeline = [startEvent('t1', 10), doneEvent('t1', 20)];
    assert.equal(
      await refreshNativeTurnTimeline(anchorLane, async () => {
        anchorLane.timeline.push(startEvent('t2', 30));
        return [startEvent('t1', 10), doneEvent('t1', 20), startEvent('t2', 30)];
      }, () => true),
      false,
      'a local anchor change mid-read rejects the sample',
    );
    assert.deepEqual(anchorLane.timeline, [startEvent('t1', 10), doneEvent('t1', 20), startEvent('t2', 30)],
      'the lane keeps the event-channel start the read lost to');
    assert.equal(anchorLane.timelineReadEpoch, 1);

    // read failure: nothing changes.
    const failedLane = createNativeLane();
    failedLane.timelineReadEpoch = 1;
    failedLane.timeline = [startEvent('t1', 10), doneEvent('t1', 20)];
    assert.equal(
      await refreshNativeTurnTimeline(failedLane, async () => { throw new Error('ipc down'); }, () => true),
      false,
      'a failed read reports false and leaves the lane untouched',
    );
    assert.deepEqual(failedLane.timeline, [startEvent('t1', 10), doneEvent('t1', 20)]);
  }

  // ---- 3. resolveNativeHydrationSnapshot ----------------------------------
  // Body-read adoption: an unadvanced epoch adopts the verified first-read
  // snapshot with no reread; an advanced epoch rereads with bounded retries
  // (each reread is accepted only when the epoch captured immediately before
  // THAT reread is unchanged when it settles; persistent churn skips rebuild
  // on both warm and cold lanes, reread IPC failure reports and keeps warm
  // lanes live); losing the lane aborts the whole adoption.
  {
    // unchanged epoch: adopt the first read directly, no reread IPC.
    const stillLane = createNativeLane();
    stillLane.timelineReadEpoch = 7;
    const consistentSaved = { items: [{ id: 1 }], hydratedAt: 1 };
    let rereads = 0;
    const stillHydration = await resolveNativeHydrationSnapshot(stillLane, 7, consistentSaved, {
      reread: async () => { rereads += 1; return { items: [{ id: 2 }] }; },
      isCurrent: () => true,
    });
    assert.deepEqual(stillHydration, { saved: consistentSaved, skip: false, aborted: false });
    assert.equal(stillHydration.saved, consistentSaved, 'the verified first-read snapshot is adopted by identity');
    assert.equal(rereads, 0, 'a stable epoch adds no reread IPC');

    // advanced epoch + stable reread: the (at-least-as-new) reread wins.
    const rereadLane = createNativeLane();
    rereadLane.timelineReadEpoch = 8;
    const rereadSaved = { items: [{ id: 3 }], hydratedAt: 2 };
    const rereadHydration = await resolveNativeHydrationSnapshot(rereadLane, 7, consistentSaved, {
      reread: async () => rereadSaved,
      isCurrent: () => true,
    });
    assert.deepEqual(rereadHydration, { saved: rereadSaved, skip: false, aborted: false });
    assert.equal(rereadHydration.saved, rereadSaved);

    // advanced epoch + null reread: falls back to the first read.
    const nullRereadLane = createNativeLane();
    nullRereadLane.timelineReadEpoch = 8;
    assert.deepEqual(
      await resolveNativeHydrationSnapshot(nullRereadLane, 7, consistentSaved, { reread: async () => null, isCurrent: () => true }),
      { saved: consistentSaved, skip: false, aborted: false },
    );

    // advanced again during every reread: warm lane abandons rebuild after 3
    // bounded attempts (live items are strictly newer than any in-flight snapshot).
    const warmLane = createNativeLane();
    warmLane.hydrated = true;
    warmLane.timelineReadEpoch = 8;
    warmLane.items = [{ id: 'warm-live', type: 'assistant', text: 'warm live answer' }];
    let warmRereads = 0;
    const warmSleeps = [];
    const warmHydration = await resolveNativeHydrationSnapshot(warmLane, 7, consistentSaved, {
      reread: async () => {
        warmRereads += 1;
        warmLane.timelineReadEpoch += 1;
        return rereadSaved;
      },
      sleep: async ms => { warmSleeps.push(ms); },
      isCurrent: () => true,
    });
    assert.deepEqual(warmHydration, { saved: null, skip: true, aborted: false },
      'a persistently advancing read skips hydration on a warm lane without aborting the session');
    assert.equal(warmRereads, 3, 'warm lane rereads are bounded at 3 attempts');
    assert.equal(warmSleeps.length, 2, 'backoff runs between attempts only, never after the final attempt');
    assert.ok(warmSleeps.every(ms => ms >= 50 && ms <= 100), 'backoff delay is a short 50-100ms pause');
    assert.deepEqual(warmLane.items, [{ id: 'warm-live', type: 'assistant', text: 'warm live answer' }]);

    // ...the cold lane must NOT adopt a snapshot from a reread whose epoch
    // changed in flight: after 3 exhausted attempts it skips hydrateNativeLane,
    // leaving live items untouched and lane.hydrated false (not falsely hydrated).
    const coldLane = createNativeLane();
    coldLane.hydrated = false;
    coldLane.timelineReadEpoch = 8;
    coldLane.items = [{ id: 'cold-live', type: 'assistant', text: 'cold live answer' }];
    let coldRereads = 0;
    const coldHydration = await resolveNativeHydrationSnapshot(coldLane, 7, consistentSaved, {
      reread: async () => {
        coldRereads += 1;
        coldLane.timelineReadEpoch += 1;
        return rereadSaved;
      },
      sleep: async () => {},
      isCurrent: () => true,
    });
    assert.deepEqual(coldHydration, { saved: null, skip: true, aborted: false },
      'an epoch-mismatched reread never overwrites live items on a cold lane');
    assert.equal(coldRereads, 3, 'cold lane rereads are bounded at 3 attempts');
    assert.equal(coldLane.hydrated, false, 'skipped cold hydration does not set hydrated');
    assert.deepEqual(coldLane.items, [{ id: 'cold-live', type: 'assistant', text: 'cold live answer' }]);

    // cold lane where only the first reread races an epoch bump: the retry
    // captures a fresh epoch, adopts the stable second reread, and skip=false
    // lets the caller hydrateNativeLane (and set hydrated=true).
    const retryColdLane = createNativeLane();
    retryColdLane.hydrated = false;
    retryColdLane.timelineReadEpoch = 8;
    let retryColdRereads = 0;
    const retryColdSleeps = [];
    const retryColdHydration = await resolveNativeHydrationSnapshot(retryColdLane, 7, consistentSaved, {
      reread: async () => {
        retryColdRereads += 1;
        if (retryColdRereads === 1) retryColdLane.timelineReadEpoch = 9;
        return rereadSaved;
      },
      sleep: async ms => { retryColdSleeps.push(ms); },
      isCurrent: () => true,
    });
    assert.deepEqual(retryColdHydration, { saved: rereadSaved, skip: false, aborted: false });
    assert.equal(retryColdRereads, 2, 'one transient epoch bump costs one retry, not three');
    assert.equal(retryColdSleeps.length, 1, 'a single retry sleeps once before the retry reread');

    // losing currentness during the backoff wait aborts before another reread.
    const abortInSleepLane = createNativeLane();
    abortInSleepLane.timelineReadEpoch = 8;
    let abortInSleepRereads = 0;
    let currentInSleep = true;
    const abortInSleep = await resolveNativeHydrationSnapshot(abortInSleepLane, 7, consistentSaved, {
      reread: async () => {
        abortInSleepRereads += 1;
        abortInSleepLane.timelineReadEpoch += 1;
        return rereadSaved;
      },
      sleep: async () => { currentInSleep = false; },
      isCurrent: () => currentInSleep,
    });
    assert.deepEqual(abortInSleep, { saved: null, skip: true, aborted: true },
      'a session that becomes non-current during backoff aborts without further rereads');
    assert.equal(abortInSleepRereads, 1);

    // reread failure: reported through onRereadFailure; both lanes keep
    // their live items (round-16 review P2: reaching the reread loop means
    // the epoch moved, so the first read is known-stale — cold lanes skip
    // too and let the recovery chain retry instead of adopting it).
    const warmFailureLane = createNativeLane();
    warmFailureLane.hydrated = true;
    warmFailureLane.timelineReadEpoch = 8;
    const reportedErrors = [];
    const warmFailure = await resolveNativeHydrationSnapshot(warmFailureLane, 7, consistentSaved, {
      reread: async () => { throw new Error('reread exploded'); },
      isCurrent: () => true,
      onRereadFailure: err => reportedErrors.push(err),
    });
    assert.deepEqual(warmFailure, { saved: null, skip: true, aborted: false });
    assert.equal(reportedErrors.length, 1);
    assert.equal(reportedErrors[0].message, 'reread exploded');

    const coldFailureLane = createNativeLane();
    coldFailureLane.hydrated = false;
    coldFailureLane.timelineReadEpoch = 8;
    const coldFailure = await resolveNativeHydrationSnapshot(coldFailureLane, 7, consistentSaved, {
      reread: async () => { throw new Error('reread exploded'); },
      isCurrent: () => true,
      onRereadFailure: err => reportedErrors.push(err),
    });
    assert.deepEqual(coldFailure, { saved: null, skip: true, aborted: false },
      'a cold lane skips instead of adopting the superseded first read when the reread fails');
    assert.equal(reportedErrors.length, 2);
    assert.equal(reportedErrors[1].message, 'reread exploded');

    // onRereadFailure is optional: a cold lane without the hook still resolves.
    const noHookLane = createNativeLane();
    noHookLane.hydrated = false;
    noHookLane.timelineReadEpoch = 8;
    assert.deepEqual(
      await resolveNativeHydrationSnapshot(noHookLane, 7, consistentSaved, {
        reread: async () => { throw new Error('reread exploded'); },
        isCurrent: () => true,
      }),
      { saved: null, skip: true, aborted: false },
    );

    // lane no longer current: the whole adoption is aborted — even when the
    // reread itself succeeded, and the failure hook is not consulted first.
    const notCurrentLane = createNativeLane();
    notCurrentLane.timelineReadEpoch = 8;
    let hookCalled = false;
    assert.deepEqual(
      await resolveNativeHydrationSnapshot(notCurrentLane, 7, consistentSaved, {
        reread: async () => rereadSaved,
        isCurrent: () => false,
        onRereadFailure: () => { hookCalled = true; },
      }),
      { saved: null, skip: true, aborted: true },
    );
    assert.equal(hookCalled, false, 'the currentness gate precedes the failure hook');

    // ...and currentness wins over a reread error too.
    const notCurrentErrorLane = createNativeLane();
    notCurrentErrorLane.timelineReadEpoch = 8;
    assert.deepEqual(
      await resolveNativeHydrationSnapshot(notCurrentErrorLane, 7, consistentSaved, {
        reread: async () => { throw new Error('reread exploded'); },
        isCurrent: () => false,
        onRereadFailure: () => { hookCalled = true; },
      }),
      { saved: null, skip: true, aborted: true },
    );
  }

  // ---- 4. resolveNativeModelRef -------------------------------------------
  // Precedence: controls owned by the active session → handoff (in-flight
  // refresh for another session cannot supply a reference for the new one)
  // → draft. The controls arm is dormant in the open tree (nativeControls
  // .modelRef is never written), so an active session with loaded controls
  // resolves null and the chip falls back to sessionModelId's legacyRef
  // ({ source: LOCAL_CONFIG, saved_model_id }) downstream — it must NOT
  // borrow the draft or handoff refs.
  {
    const legacyRef = modelId => ({ source: 'LOCAL_CONFIG', saved_model_id: modelId });
    const controlsRef = legacyRef('gpt-controls');
    const draftRef = legacyRef('gpt-draft');
    const handoffRef = legacyRef('gpt-handoff');

    // controls arm: matching controls session wins outright.
    assert.equal(
      resolveNativeModelRef({
        activeId: 'sess-1', controlsSessionId: 'sess-1', controlsModelRef: controlsRef, draftModelRef: draftRef, handoffModelRef: handoffRef,
      }),
      controlsRef,
      'controls owned by the active session supply the reference',
    );

    // null-modelRef arm (dormant controls): resolves null — no borrowing.
    assert.equal(
      resolveNativeModelRef({
        activeId: 'sess-1', controlsSessionId: 'sess-1', controlsModelRef: null, draftModelRef: draftRef, handoffModelRef: handoffRef,
      }),
      null,
      'loaded controls without a modelRef resolve null; draft/handoff refs are not borrowed',
    );

    // handoff arm: in-flight refresh for another session → handoff ref.
    assert.equal(
      resolveNativeModelRef({
        activeId: 'sess-1', controlsSessionId: 'sess-2', controlsModelRef: controlsRef, draftModelRef: draftRef, handoffModelRef: handoffRef,
      }),
      handoffRef,
      'controls aimed at another session cannot supply the active session reference',
    );
    assert.equal(
      resolveNativeModelRef({
        activeId: 'sess-1', controlsSessionId: 'sess-2', controlsModelRef: controlsRef, draftModelRef: draftRef, handoffModelRef: null,
      }),
      null,
      'a null handoff ref resolves null; the draft ref is not borrowed',
    );

    // controls never loaded (session id null) still routes through handoff.
    assert.equal(
      resolveNativeModelRef({
        activeId: 'sess-1', controlsSessionId: null, controlsModelRef: controlsRef, draftModelRef: draftRef, handoffModelRef: handoffRef,
      }),
      handoffRef,
    );

    // draft arm: no active session yet → the draft selection.
    assert.equal(
      resolveNativeModelRef({
        activeId: null, controlsSessionId: 'sess-2', controlsModelRef: controlsRef, draftModelRef: draftRef, handoffModelRef: handoffRef,
      }),
      draftRef,
      'without an active session the draft ref wins',
    );
    assert.equal(
      resolveNativeModelRef({ activeId: '', controlsSessionId: null, controlsModelRef: null, draftModelRef: null, handoffModelRef: null }),
      null,
    );
  }

  // ---- 5. persistNativeSessionModelRef ------------------------------------
  // LOCAL_CONFIG selections persist through the public set_session_model host
  // command; any other ref source (the closed-source arm) is rejected, and
  // the persisted model id reads back through the same handoff shape.
  {
    const writes = [];
    const invoke = async (command, args) => {
      writes.push([command, args]);
      return { ok: true };
    };
    const ref = { source: 'LOCAL_CONFIG', saved_model_id: 'gpt-5.1' };
    const result = await persistNativeSessionModelRef(invoke, 'sess-9', ref);
    assert.deepEqual(result, { ok: true }, 'the host result is passed through');
    assert.deepEqual(writes, [['set_session_model', { sessionId: 'sess-9', modelId: 'gpt-5.1' }]],
      'the saved_model_id is persisted under the session via set_session_model');

    // round-trip: a follow-up controls snapshot for the same session reads
    // the persisted selection back through the resolver.
    const readBack = resolveNativeModelRef({
      activeId: 'sess-9',
      controlsSessionId: 'sess-9',
      controlsModelRef: { source: 'LOCAL_CONFIG', saved_model_id: writes[0][1].modelId },
      draftModelRef: null,
      handoffModelRef: null,
    });
    assert.deepEqual(readBack, ref, 'the persisted ref reads back through the controls arm');
    assert.equal(readBack.source, 'LOCAL_CONFIG');
    assert.equal(readBack.saved_model_id, 'gpt-5.1');

    // invalid inputs are rejected with the exact message.
    await assert.rejects(
      () => persistNativeSessionModelRef(invoke, null, ref),
      /^Error: Invalid session model selection$/,
      'a missing session id is rejected',
    );
    await assert.rejects(() => persistNativeSessionModelRef(invoke, '', ref), /^Error: Invalid session model selection$/);
    await assert.rejects(() => persistNativeSessionModelRef(invoke, 'sess-9', null), /^Error: Invalid session model selection$/);
    assert.equal(writes.length, 1, 'rejected selections never reach the host');

    // the closed-source account-platform arm is not part of the open bridge.
    await assert.rejects(
      () => persistNativeSessionModelRef(invoke, 'sess-9', { source: 'ACCOUNT_PLATFORM', saved_model_id: 'gpt-5.1' }),
      /^Error: Invalid session model selection$/,
      'non-LOCAL_CONFIG sources are rejected',
    );

    // blank and non-string saved_model_id are rejected.
    await assert.rejects(
      () => persistNativeSessionModelRef(invoke, 'sess-9', { source: 'LOCAL_CONFIG', saved_model_id: '   ' }),
      /^Error: Invalid session model selection$/,
    );
    await assert.rejects(
      () => persistNativeSessionModelRef(invoke, 'sess-9', { source: 'LOCAL_CONFIG', saved_model_id: 5 }),
      /^Error: Invalid session model selection$/,
    );
    assert.equal(writes.length, 1);
  }

  // ---- 6. runtimeOperationFor ---------------------------------------------
  // The notice-kind → operation lookup: the documented operations are the
  // strings beginRuntimeOperation records per agent (install / login /
  // switch-account); unknown agents and any falsy input normalize to ''.
  {
    const operations = {
      'codex-agent': 'install',
      'gemini-agent': 'login',
      'claude-agent': 'switch-account',
    };
    assert.equal(runtimeOperationFor(operations, 'codex-agent'), 'install');
    assert.equal(runtimeOperationFor(operations, 'gemini-agent'), 'login');
    assert.equal(runtimeOperationFor(operations, 'claude-agent'), 'switch-account');
    assert.equal(runtimeOperationFor(operations, 'unknown-agent'), '', 'an agent without an operation resolves to empty');
    assert.equal(runtimeOperationFor(operations, ''), '', 'empty agent id resolves to empty');
    assert.equal(runtimeOperationFor(operations, null), '');
    assert.equal(runtimeOperationFor(operations), '');
    assert.equal(runtimeOperationFor(null, 'codex-agent'), '', 'no operations record resolves to empty');
    assert.equal(runtimeOperationFor(undefined, 'codex-agent'), '');
    assert.equal(runtimeOperationFor({}, 'codex-agent'), '');
    assert.equal(runtimeOperationFor({ 'quiet-agent': '' }, 'quiet-agent'), '', 'a cleared operation normalizes to empty');
  }

  console.log('codex_native_state_machines: ok');
} finally {
  rmSync(temp, { recursive: true, force: true });
}
