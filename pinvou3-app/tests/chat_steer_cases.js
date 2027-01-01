// Run through scheduled_tasks_unit.test.js to share its desktop and web bridge fixtures.
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const { deferred } = require('./helpers/deferred.mjs');

module.exports = function runChatSteerCases({ createBridgeHarness, indexHtml, tick }) {
  async function desktopSendChecksTheDisplayedMode() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const sid = 'chat-mode-mismatch';
    let backendMode = 'yolo';
    let failRead = false;
    let nextModeRead;
    const submissions = [];
    handlers.get_mode_state = () => {
      if (failRead) throw new Error('fixture mode read failed');
      if (nextModeRead) {
        const response = nextModeRead;
        nextModeRead = null;
        return response;
      }
      return { mode: backendMode };
    };
    handlers.chat = (args) => {
      submissions.push(args);
      if (args.expectedMode !== backendMode) throw new Error('session_mode_changed');
      // A legacy native reply may confirm admission without a turn generation.
      if (args.message === 'confirmed mode') return;
      return String(submissions.length);
    };
    await bridge.sessions.switchToSession(sid);
    assert.equal(bridge.state.get('chat').modeState.mode, 'yolo');
    backendMode = 'plan';
    await assert.rejects(bridge.chat.sendMessage('mode mismatch'), /session_mode_changed/);
    assert.equal(submissions[0].expectedMode, 'yolo');
    assert.equal(bridge.state.get('chat').modeState.mode, 'plan');
    assert.equal(bridge.state.get('chat').messages.length, 0);

    // A delayed composer or attachment preflight must keep the clicked mode
    // even if the display and native state agree on a newer value by dispatch.
    await assert.rejects(bridge.chat.sendMessage('prepared under YOLO', {}, null, 'yolo'), /session_mode_changed/);
    assert.equal(submissions[1].expectedMode, 'yolo');

    let completeOldRead;
    nextModeRead = new Promise((resolve) => { completeOldRead = resolve; });
    const oldRefresh = bridge.interaction.syncModeState();
    await bridge.interaction.syncModeState();
    completeOldRead({ mode: 'yolo' });
    await oldRefresh;
    assert.equal(bridge.state.get('chat').modeState.mode, 'plan');

    let publishedMode;
    const unsubscribe = bridge.state.subscribe('chat', (snapshot) => { publishedMode = snapshot.modeState.mode; });
    failRead = true;
    await bridge.interaction.syncModeState();
    assert.equal(publishedMode, null);
    await assert.rejects(bridge.chat.sendMessage('unconfirmed mode'), /session_mode_changed/);
    assert.equal(submissions.length, 2);
    assert.equal(bridge.state.get('chat').messages.length, 0);

    failRead = false;
    await bridge.interaction.syncModeState();
    assert.equal(publishedMode, 'plan');
    nextModeRead = {};
    await bridge.interaction.syncModeState();
    assert.strictEqual(publishedMode, null, 'a successful read without mode must clear the published Plan');
    await assert.rejects(bridge.chat.sendMessage('no confirmed mode'), /session_mode_changed/);
    nextModeRead = { mode: 'unrecognized-mode' };
    await bridge.interaction.syncModeState();
    await assert.rejects(bridge.chat.sendMessage('unknown mode value'), /session_mode_changed/);

    await bridge.interaction.syncModeState();
    assert.equal(publishedMode, 'plan');
    handlers.set_plan_mode_next = () => ({});
    await bridge.interaction.setPlanModeNext();
    assert.strictEqual(publishedMode, null, 'a mode-setting acknowledgement without mode must leave it unconfirmed');
    await assert.rejects(bridge.chat.sendMessage('unconfirmed mode acknowledgement'), /session_mode_changed/);
    assert.equal(submissions.length, 2, 'ambiguous authoritative replies must never call native chat');

    await bridge.interaction.syncModeState();
    assert.equal(publishedMode, 'plan');
    await bridge.chat.sendMessage('confirmed mode', {}, null, 'plan');
    assert.equal(submissions.length, 3);
    assert.equal(submissions[2].expectedMode, 'plan');

    let steered = 0;
    handlers.steer_chat = () => {
      steered++;
      return 'steer-1';
    };
    assert.equal(await bridge.chat.sendMessage('follow up in the running Plan turn', {}, null, 'plan'), 'restored');
    assert.equal(steered, 0, 'host-only turn identity cannot authorize native steering');
    assert.equal(bridge.state.get('chat').queued.length, 0, 'uncertain follow-ups must wait for explicit resend');
    const [followUp] = bridge.state.get('chat').unsentDrafts;
    assert.equal(followUp.text, 'follow up in the running Plan turn');
    assert.equal(submissions.length, 3);
    backendMode = 'yolo';
    await bridge.interaction.syncModeState();
    const planTarget = bridge.chat.captureSteerTarget(sid);
    assert.equal(planTarget.mode, 'plan');
    assert.equal(await bridge.chat.sendMessage('next YOLO turn', { followUpSessionId: sid }, null, 'yolo', { steerTarget: planTarget }), true);
    assert.equal(steered, 0, 'do not steer a running Plan turn under a YOLO composer');
    assert.equal(bridge.state.get('chat').queued[0].text, 'next YOLO turn');
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    await tick();
    assert.equal(submissions[3].expectedMode, 'yolo');
    assert.equal(submissions.length, 4, 'turn completion must not resend the held follow-up');
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    assert.equal(await bridge.chat.sendMessage('follow-up delayed by preparation', { followUpSessionId: sid }, null, 'yolo'), 'restored');
    assert.equal(submissions.length, 4, 'completion during preparation cannot turn a follow-up into a new send');
    const destination = { sessionId: sid, draftEpoch: bridge.state.get('sessions').draftEpoch, maxLength: 100000 };
    assert.equal(bridge.chat.takeUnsentDraft(followUp.id, destination), true);
    assert.equal(await bridge.chat.sendMessage(bridge.chat.getComposerDraft(), {}, null, 'yolo'), true);
    assert.equal(submissions[4].message, 'follow up in the running Plan turn');
    unsubscribe();
  }

  async function desktopSteerBindsTheCapturedNativeTurn() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const sid = 'chat-bound-steer-generation';
    let generation = '17';
    const steers = [];
    const sends = [];
    handlers.get_mode_state = () => ({ mode: 'auto', ask_on_guardrail: true });
    handlers.chat = ({ expectedMode, message }) => {
      assert.equal(expectedMode, 'auto');
      sends.push(message);
      return generation;
    };
    handlers.steer_chat = (args) => {
      steers.push(args);
      return 'steer-1';
    };
    await bridge.sessions.switchToSession(sid);
    assert.equal(await bridge.chat.sendMessage('first', {}, null, 'auto'), true);
    const target = bridge.chat.captureSteerTarget(sid);
    assert.equal(target.sessionId, sid);
    assert.equal(target.generation, '17');
    assert.equal(await bridge.chat.sendMessage('matching follow-up', { followUpSessionId: sid }, null, 'auto', {
      steerTarget: target,
    }), true);
    await tick();
    assert.equal(steers.length, 1);
    assert.deepEqual(
      new Set(Object.keys(steers[0])),
      new Set(['content', 'expectedTurnGeneration', 'sessionId']),
      'checked steer sends precisely the native command payload',
    );
    assert.equal(steers[0].sessionId, sid);
    assert.equal(steers[0].content, 'matching follow-up');
    assert.equal(steers[0].expectedTurnGeneration, '17');
    await harness.emit('chat:steer_committed', { session_id: sid, steer_id: 'steer-1' });
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    await tick();
    generation = '18';
    assert.equal(await bridge.chat.sendMessage('second', {}, null, 'auto'), true);
    assert.equal(await bridge.chat.sendMessage('old follow-up', { followUpSessionId: sid }, null, 'auto', {
      steerTarget: target,
    }), 'restored');
    assert.equal(steers.length, 1, 'the previous turn cannot be retargeted to the new generation');
    assert.ok(bridge.state.get('chat').unsentDrafts.some(item => item.text === 'old follow-up'));
    const secondTarget = bridge.chat.captureSteerTarget(sid);
    const delayedFollowUp = bridge.chat.sendMessage('late during attachment preparation', { followUpSessionId: sid }, null, 'auto', {
      steerTarget: secondTarget,
    });
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    assert.equal(await delayedFollowUp, 'restored');
    assert.deepEqual(sends, ['first', 'second']);
    assert.equal(steers.length, 1);
    assert.ok(bridge.state.get('chat').unsentDrafts.some(item => item.text === 'late during attachment preparation'));

    generation = '19';
    assert.equal(await bridge.chat.sendMessage('third', {}, null, 'auto'), true);
    const rejected = deferred();
    handlers.steer_chat = () => rejected.promise;
    assert.equal(await bridge.chat.sendMessage('checked steer refused', { followUpSessionId: sid }, null, 'auto', {
      steerTarget: bridge.chat.captureSteerTarget(sid),
    }), true);
    bridge.chat.setComposerDraft('new independent draft');
    rejected.reject(new Error('steer_chat_not_enqueued: original turn changed'));
    await tick();
    assert.equal(bridge.chat.getComposerDraft(), 'new independent draft');
    assert.ok(bridge.state.get('chat').unsentDrafts.some(item => item.text === 'checked steer refused'));
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    await tick();
    assert.deepEqual(sends, ['first', 'second', 'third']);
  }

  async function desktopCheckedSteerRecoveryDoesNotResend() {
    for (const outcome of ['retired', 'dropped', 'timeout', 'timeout-empty', 'timeout-late-commit', 'timeout-late-drop',
      'timeout-late-before-done', 'timeout-late-refused', 'timeout-late-no-engine', 'timeout-late-channel-full',
      'timeout-late-uncertain', 'withdraw-unconfirmed', 'committed']) {
      const timers = [];
      const harness = createBridgeHarness(null, {
        setTimeout(fn, ms) { timers.push({ fn, ms }); return timers.length; },
        clearTimeout() {},
      });
      const { bridge, handlers } = harness;
      const sid = `checked-steer-${outcome}`;
      let mode = 'auto';
      const sends = [];
      handlers.get_mode_state = () => ({ mode });
      handlers.chat = args => {
        assert.equal(args.expectedMode, mode);
        sends.push(args.message);
        return String(sends.length);
      };
      const transportTimeout = outcome.startsWith('timeout');
      const lateAccept = deferred();
      handlers.steer_chat = () => transportTimeout ? lateAccept.promise : 'steer-checked';
      handlers.withdraw_steer = () => outcome === 'withdraw-unconfirmed' ? 'not_pending' : 'retired';
      await bridge.sessions.switchToSession(sid);
      await bridge.chat.sendMessage('running turn', {}, null, 'auto');
      const target = bridge.chat.captureSteerTarget(sid);
      assert.equal(await bridge.chat.sendMessage('checked follow-up', { followUpSessionId: sid }, null, 'auto', { steerTarget: target }), true);
      await tick();
      mode = 'yolo';
      await bridge.interaction.syncModeState();
      assert.equal(await bridge.chat.sendMessage('ordinary next turn', { followUpSessionId: sid }, null, 'yolo', { steerTarget: target }), true);
      const composer = outcome === 'timeout-empty' ? '' : 'occupied composer';
      bridge.chat.setComposerDraft(composer);
      if (outcome === 'timeout-late-before-done') {
        timers.find(entry => entry.ms === 25000).fn();
        await tick();
        lateAccept.resolve('steer-checked');
        await tick();
        assert.equal(bridge.state.get('chat').queued[0]?.unconfirmed, true);
        assert.equal(bridge.state.get('chat').queued[0]?.steerId, 'steer-checked');
      }
      await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
      await tick();
      if (outcome !== 'timeout-late-before-done') assert.deepEqual(sends, ['running turn']);
      if (outcome === 'timeout-late-before-done') {
        assert.deepEqual(sends, ['running turn', 'ordinary next turn']);
      } else if (outcome === 'retired' || outcome === 'withdraw-unconfirmed' || transportTimeout) {
        const timer = timers.find(entry => entry.ms === (transportTimeout ? 25000 : 60000));
        assert.ok(timer, outcome);
        timer.fn();
      } else {
        await harness.emit(`chat:steer_${outcome}`, { session_id: sid, steer_id: 'steer-checked' });
      }
      await tick();
      await tick();
      assert.deepEqual(sends, ['running turn', 'ordinary next turn']);
      const held = transportTimeout || outcome === 'withdraw-unconfirmed';
      if (held) {
        const queue = bridge.state.get('chat').queued;
        assert.equal(queue.length, 1, outcome);
        assert.equal(queue[0].text, 'checked follow-up', outcome);
        assert.equal(queue[0].unconfirmed, true, outcome);
        assert.equal((bridge.state.get('chat').unsentDrafts || []).some(item => item.text === 'checked follow-up'), false);
        if (outcome === 'timeout-late-commit' || outcome === 'timeout-late-drop') {
          lateAccept.resolve('steer-checked');
          await tick();
          assert.equal(bridge.state.get('chat').queued[0]?.steerId, 'steer-checked');
          assert.equal(bridge.state.get('chat').queued[0]?.unconfirmed, true);
          await harness.emit(`chat:steer_${outcome === 'timeout-late-commit' ? 'committed' : 'dropped'}`, {
            session_id: sid, steer_id: 'steer-checked',
          });
          await tick();
          assert.equal(bridge.state.get('chat').queued.length, 0);
          assert.equal((bridge.state.get('chat').unsentDrafts || []).some(item => item.text === 'checked follow-up'), outcome === 'timeout-late-drop');
          assert.deepEqual(sends, ['running turn', 'ordinary next turn']);
        } else if (['timeout-late-refused', 'timeout-late-no-engine', 'timeout-late-channel-full', 'timeout-late-uncertain'].includes(outcome)) {
          const refusalReasons = {
            'timeout-late-refused': 'steer target changed',
            'timeout-late-no-engine': 'no live engine',
            'timeout-late-channel-full': 'channel full',
          };
          const refused = Object.hasOwn(refusalReasons, outcome);
          lateAccept.reject(new Error(refused ? `steer_chat_not_enqueued: ${refusalReasons[outcome]}` : 'transport disconnected'));
          await tick();
          assert.equal(bridge.state.get('chat').queued.length, refused ? 0 : 1);
          assert.equal((bridge.state.get('chat').unsentDrafts || []).some(item => item.text === 'checked follow-up'), refused);
          assert.deepEqual(sends, ['running turn', 'ordinary next turn']);
        }
        assert.equal(bridge.chat.getComposerDraft(), composer);
        continue;
      }
      const retained = (bridge.state.get('chat').unsentDrafts || []).some(item => item.text === 'checked follow-up');
      assert.equal(retained, outcome !== 'committed', outcome);
      assert.equal(bridge.state.get('chat').queued.length, 0);
      assert.equal(bridge.chat.getComposerDraft(), composer);
    }
  }

  async function desktopCheckedDropKeepsChipWhenRecoveryIsFull() {
    const harness = createBridgeHarness(null, {
      setTimeout() { return 1; },
      clearTimeout() {},
    });
    const { bridge, handlers } = harness;
    const sid = 'checked-steer-full-recovery';
    const sends = [];
    handlers.get_mode_state = () => ({ mode: 'auto' });
    handlers.chat = args => {
      sends.push(args.message);
      return '17';
    };
    handlers.steer_chat = () => 'steer-full-recovery';
    await bridge.sessions.switchToSession(sid);
    assert.equal(await bridge.chat.sendMessage('running turn', {}, null, 'auto'), true);
    assert.equal(await bridge.chat.sendMessage('checked follow-up', { followUpSessionId: sid }, null, 'auto', {
      steerTarget: bridge.chat.captureSteerTarget(sid),
    }), true);
    await tick();
    bridge.chat.setComposerDraft('occupied composer');
    for (let index = 0; index < 256; index++) {
      assert.equal(bridge.chat.retainUnsentDraft('old recovery ' + index), true);
    }
    await harness.emit('chat:steer_dropped', { session_id: sid, steer_id: 'steer-full-recovery' });
    await tick();
    const { queued, unsentDrafts } = bridge.state.get('chat');
    assert.equal(queued.length, 1);
    assert.equal(queued[0].text, 'checked follow-up');
    assert.equal(queued[0].unconfirmed, true);
    assert.equal(unsentDrafts.length, 256);
    assert.equal(unsentDrafts[0].text, 'old recovery 0');
    assert.equal(unsentDrafts.at(-1).text, 'old recovery 255');
    assert.equal(bridge.chat.getComposerDraft(), 'occupied composer');
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    await tick();
    assert.deepEqual(sends, ['running turn']);
    assert.equal(bridge.state.get('chat').queued[0].text, 'checked follow-up');
  }

  async function desktopQueueRefusalPreservesOrderAfterHeldChipSettles() {
    const timers = [];
    const { bridge, handlers, emit } = createBridgeHarness(null, {
      setTimeout(fn, ms) { timers.push({ fn, ms }); return timers.length; },
      clearTimeout() {},
    });
    const sid = 'checked-held-prior-settlement';
    let mode = 'auto';
    const heldSteer = deferred();
    const firstQueued = deferred();
    const sends = [];
    handlers.get_mode_state = () => ({ mode });
    handlers.chat = args => {
      sends.push(args.message);
      return args.message === 'first ordinary' ? firstQueued.promise : String(sends.length);
    };
    handlers.steer_chat = () => heldSteer.promise;
    handlers.withdraw_steer = () => 'retired';
    await bridge.sessions.switchToSession(sid);
    await bridge.chat.sendMessage('running turn', {}, null, 'auto');
    const target = bridge.chat.captureSteerTarget(sid);
    await bridge.chat.sendMessage('held follow-up', { followUpSessionId: sid }, null, 'auto', { steerTarget: target });
    await tick();
    timers.find(entry => entry.ms === 25000).fn();
    await tick();
    mode = 'plan';
    await bridge.interaction.syncModeState();
    for (const text of ['first ordinary', 'second ordinary']) {
      await bridge.chat.sendMessage(text, { followUpSessionId: sid }, null, 'plan', { steerTarget: target });
    }
    mode = 'auto';
    await emit('chat:done', { session_id: sid, status: 'Completed' });
    await tick();
    assert.deepEqual(sends, ['running turn', 'first ordinary']);
    heldSteer.resolve('steer-held-preceding');
    await tick();
    await emit('chat:steer_dropped', { session_id: sid, steer_id: 'steer-held-preceding' });
    await tick();
    firstQueued.reject(new Error('session_mode_changed'));
    await tick();
    await tick();
    const queue = bridge.state.get('chat').queued;
    assert.deepEqual(Array.from(queue, item => item.text), ['first ordinary', 'second ordinary']);
    assert.equal(queue[0].modeChanged, true);
    assert.deepEqual(sends, ['running turn', 'first ordinary']);
  }

  async function desktopCheckedWatchdogUsesLiveQueue() {
    for (const cancelChecked of [true, false]) {
      const timers = [];
      const harness = createBridgeHarness(null, {
        setTimeout(fn, ms) { timers.push({ fn, ms }); return timers.length; },
        clearTimeout() {},
      });
      const { bridge, handlers } = harness;
      const sid = `checked-watchdog-${cancelChecked}`;
      let mode = 'auto';
      const sends = [];
      handlers.get_mode_state = () => ({ mode });
      handlers.chat = args => { sends.push(args.message); return String(sends.length); };
      const withdrawal = deferred();
      let withdrawCount = 0;
      handlers.steer_chat = () => 'steer-live-queue';
      handlers.withdraw_steer = () => ++withdrawCount === 1 ? withdrawal.promise : 'retired';
      await bridge.sessions.switchToSession(sid);
      await bridge.chat.sendMessage('running turn', {}, null, 'auto');
      const target = bridge.chat.captureSteerTarget(sid);
      await bridge.chat.sendMessage('checked follow-up', { followUpSessionId: sid }, null, 'auto', { steerTarget: target });
      await tick();
      mode = 'yolo';
      await bridge.interaction.syncModeState();
      await bridge.chat.sendMessage('ordinary remove candidate', { followUpSessionId: sid }, null, 'yolo', { steerTarget: target });
      await bridge.chat.sendMessage('ordinary tail', { followUpSessionId: sid }, null, 'yolo', { steerTarget: target });
      bridge.chat.setComposerDraft('occupied composer');
      await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
      await tick();
      timers.find(entry => entry.ms === 60000).fn();
      await tick();
      assert.equal(withdrawCount, 1);
      const removeText = cancelChecked ? 'checked follow-up' : 'ordinary remove candidate';
      const item = bridge.state.get('chat').queued.find(entry => entry.text === removeText);
      bridge.chat.removeQueued(item.id);
      withdrawal.resolve('retired');
      await tick();
      await tick();
      assert.deepEqual(sends, ['running turn', cancelChecked ? 'ordinary remove candidate' : 'ordinary tail']);
      assert.equal((bridge.state.get('chat').unsentDrafts || []).some(entry => entry.text === 'checked follow-up'), !cancelChecked);
      assert.equal(bridge.chat.getComposerDraft(), 'occupied composer');
      assert.equal(bridge.state.get('chat').queued.some(entry => entry.text === 'checked follow-up'), false);
    }
  }

  async function desktopDirectModeRefusalWakesOrdinaryQueue() {
    const { bridge, handlers } = createBridgeHarness();
    const sid = 'direct-mode-refusal-queue';
    let mode = 'auto';
    const refused = deferred();
    const sends = [];
    handlers.get_mode_state = () => ({ mode });
    handlers.chat = args => {
      sends.push(args.message);
      return args.message === 'refused first send' ? refused.promise : '19';
    };
    await bridge.sessions.switchToSession(sid);
    const first = bridge.chat.sendMessage('refused first send', {}, null, 'auto');
    await tick();
    mode = 'yolo';
    await bridge.interaction.syncModeState();
    await bridge.chat.sendMessage('ordinary next mode', { followUpSessionId: sid }, null, 'yolo', {
      steerTarget: bridge.chat.captureSteerTarget(sid),
    });
    assert.equal(bridge.state.get('chat').queued[0]?.text, 'ordinary next mode');
    refused.reject(new Error('session_mode_changed'));
    await assert.rejects(first, /session_mode_changed/);
    await tick();
    assert.deepEqual(sends, ['refused first send', 'ordinary next mode']);
    assert.equal(bridge.state.get('chat').queued.length, 0);
  }

  async function desktopQueueIgnoresLateModeAcknowledgments() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const sid = 'chat-delayed-mode-ack';
    let mode = 'plan';
    let failRead = false;
    let firstAck;
    let nextAck;
    let steerCalls = 0;
    handlers.get_mode_state = () => {
      if (failRead) throw new Error('fixture mode read failed');
      return { mode };
    };
    handlers.chat = ({ message, expectedMode }) => {
      assert.equal(expectedMode, mode);
      if (message === 'first Plan') return new Promise((resolve) => { firstAck = resolve; });
      if (message === 'next YOLO') return new Promise((resolve) => { nextAck = resolve; });
    };
    handlers.steer_chat = () => { steerCalls++; return 'steer-1'; };
    await bridge.sessions.switchToSession(sid);

    const firstSend = bridge.chat.sendMessage('first Plan', {}, null, 'plan');
    await tick();
    mode = 'yolo';
    await bridge.interaction.syncModeState();
    await bridge.chat.sendMessage('next YOLO', {}, null, 'yolo');
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    await tick();
    assert.equal(typeof nextAck, 'function');

    const buffer = harness.desktopChatBuffer(sid);
    const nextAdmission = buffer.localTurnAdmission;
    const echo = { session_id: sid, content: 'next YOLO' };
    await harness.emit('chat:user_message', echo);
    assert.strictEqual(buffer.deferredRemoteUserEvent?.payload, echo);

    mode = 'plan';
    await bridge.interaction.syncModeState();
    firstAck('3');
    await firstSend;
    assert.strictEqual(buffer.localTurnAdmission, nextAdmission);
    assert.strictEqual(buffer.deferredRemoteUserEvent?.payload, echo,
      'an acknowledgment for the old turn must keep the next turn’s deferred echo');
    failRead = true;
    await bridge.interaction.syncModeState();
    await assert.rejects(bridge.chat.sendMessage('unknown while busy', {}, null, null), /session_mode_changed/);
    assert.equal(bridge.state.get('chat').queued.length, 0);
    failRead = false;
    await bridge.interaction.syncModeState();
    await bridge.chat.sendMessage('another Plan', {}, null, 'plan');
    assert.equal(steerCalls, 0);
    const queued = bridge.state.get('chat').queued[0];
    assert.equal(queued.text, 'another Plan');
    assert.equal(await bridge.chat.interruptAndSendQueued(sid, queued.id, null), false);
    assert.equal(bridge.state.get('chat').queued[0].id, queued.id);
    assert.equal(harness.calls.some((call) => call.cmd === 'cancel_generation'), false);
    nextAck('4');
    await tick();
    assert.equal(buffer.localTurnAdmission.generation, '4');
    assert.equal(buffer.deferredRemoteUserEvent, null);
  }

  async function desktopLateRejectionKeepsSuccessorStreaming() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const sid = 'chat-delayed-rejection';
    let mode = 'plan';
    const first = deferred();
    const second = deferred();
    handlers.get_mode_state = () => ({ mode });
    handlers.chat = ({ expectedMode }) => expectedMode === 'plan' ? first.promise : second.promise;
    await bridge.sessions.switchToSession(sid);

    const firstSend = bridge.chat.sendMessage('first Plan', {}, null, 'plan');
    const invalidated = 'send_user_message failed: turn reservation invalidated or no longer active';
    const rejected = assert.rejects(firstSend, error => error === invalidated);
    await tick();
    mode = 'yolo';
    await bridge.interaction.syncModeState();
    assert.equal(await bridge.chat.sendMessage('next YOLO', {}, null, 'yolo'), true);
    await harness.emit('chat:done', {
      session_id: sid,
      generation: 3,
      status: 'Interrupted',
      error: null,
      shell_cleanup_failed: false,
      operation_rejected: false,
    });
    await tick();
    assert.equal(harness.calls.filter(call => call.cmd === 'chat').length, 2);

    second.resolve('4');
    await tick();
    await harness.emit('chat:delta', { session_id: sid, text: 'next' });
    const stream = bridge.state.get('chat').chatItems.find(item => item.type === 'assistant' && item.text === 'next');
    assert.ok(stream, 'the successor is already streaming');
    first.reject(invalidated);
    await rejected;
    await harness.emit('chat:delta', { session_id: sid, text: ' continues' });

    const chat = bridge.state.get('chat');
    assert.equal(chat.busy, true, 'late rejection must keep the successor busy');
    assert.equal(chat.chatItems.find(item => item.id === stream.id)?.text, 'next continues');
    assert.equal(chat.chatItems.some(item => item.type === 'user' && item.text === 'first Plan'), false);
    assert.equal(harness.desktopChatBuffer(sid).localTurnAdmission.generation, '4');
  }

  async function desktopQueueKeepsStaleHeadDuringModeRefresh() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const sid = 'chat-stale-queue-head';
    let mode = 'plan';
    let nextRead = null;
    let modeReads = 0;
    const admitted = [];
    handlers.get_mode_state = () => {
      modeReads += 1;
      return nextRead || { mode };
    };
    handlers.chat = ({ message, expectedMode }) => {
      if (expectedMode !== mode) throw new Error('session_mode_changed');
      admitted.push(message);
      return String(admitted.length);
    };
    await bridge.sessions.switchToSession(sid);
    await bridge.chat.sendMessage('first Plan', {}, null, 'plan');
    mode = 'yolo';
    await bridge.interaction.syncModeState();
    await bridge.chat.sendMessage('queued under YOLO', {}, null, 'yolo');
    mode = 'plan';
    let finishRefresh;
    nextRead = new Promise((resolve) => { finishRefresh = resolve; });
    const readsBeforeRejection = modeReads;
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    await tick();
    const staleHead = bridge.state.get('chat').queued[0];
    assert.equal(staleHead.modeChanged, true, 'restore the old head while the refresh is pending');
    assert.equal(modeReads, readsBeforeRejection + 1, 'a rejected queued send must refresh the active mode');
    await bridge.chat.sendMessage('next Plan', {}, null, 'plan');
    assert.deepEqual(admitted, ['first Plan']);
    bridge.chat.removeQueued(staleHead.id);
    await tick();
    assert.deepEqual(admitted, ['first Plan', 'next Plan']);
    finishRefresh({ mode });
  }

  async function desktopQueueResumesInItsConfirmedMode(includeHeld = false) {
    const timers = [];
    const harness = includeHeld ? createBridgeHarness(null, {
      setTimeout(fn, ms) { timers.push({ fn, ms }); return timers.length; },
      clearTimeout() {},
    }) : createBridgeHarness();
    const { bridge, handlers } = harness;
    const sid = 'chat-confirm-queue-mode';
    let mode = 'yolo';
    const admitted = [];
    handlers.get_mode_state = () => ({ mode });
    handlers.set_plan_mode_next = () => { throw new Error('mode_switch_failed'); };
    handlers.exit_plan_to_yolo = () => ({ mode: 'yolo' });
    handlers.chat = ({ message, expectedMode }) => {
      if (expectedMode !== mode) throw new Error('session_mode_changed');
      admitted.push({ message, expectedMode });
      return String(admitted.length);
    };
    await bridge.sessions.switchToSession(sid);
    await bridge.chat.sendMessage('active YOLO', {}, null, 'yolo');
    if (includeHeld) {
      handlers.steer_chat = () => new Promise(() => {});
      await bridge.chat.sendMessage('checked held follow-up', { followUpSessionId: sid }, null, 'yolo', {
        steerTarget: bridge.chat.captureSteerTarget(sid),
      });
      await tick();
      timers.find(entry => entry.ms === 25000).fn();
      await tick();
      assert.equal(bridge.state.get('chat').queued[0]?.unconfirmed, true);
    }
    mode = 'plan';
    await bridge.interaction.syncModeState();
    await bridge.chat.sendMessage('first queued Plan', {}, null, 'plan');
    await bridge.chat.sendMessage('second queued Plan', {}, null, 'plan');

    mode = 'yolo';
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    await tick();
    const queue = () => bridge.state.get('chat').queued.filter(item => !item.unconfirmed);
    assert.equal(queue()[0]?.modeChanged, true, 'native refusal parks the queue head');
    await bridge.interaction.exitPlanToYolo(sid);
    await bridge.interaction.setPlanModeNext();
    assert.equal(queue()[0]?.modeChanged, true, 'other modes and failed switches cannot resume the head');
    assert.equal(admitted.length, 1);

    mode = 'plan';
    await bridge.interaction.syncModeState();
    assert.equal(queue()[0]?.modeChanged, true, 'a background refresh does not confirm a resend');
    assert.equal(admitted.length, 1);

    const parked = queue()[0];
    await bridge.interaction.syncModeState({ sessionId: sid, itemId: parked.id + 1, mode: 'plan' });
    assert.equal(admitted.length, 1, 'a replaced queue head cannot reuse the click');

    // Execute the actual menu callback and its ChatView handler with the bridge
    // harness. Selecting the current Plan mode must read, not reset the plan.
    const controls = fs.readFileSync(path.join(__dirname, '..', 'src', 'features', 'chat', 'composer-controls.jsx'), 'utf8');
    const switchBody = controls.slice(controls.indexOf('async function switchTo(target)'), controls.indexOf('const optCls', controls.indexOf('async function switchTo(target)')));
    const handlerBody = indexHtml.slice(indexHtml.indexOf('const parkedQueueHead = '), indexHtml.indexOf('// The plan-stuck card', indexHtml.indexOf('const parkedQueueHead = ')));
    assert.match(indexHtml, /<ComposerModeChip[^>]+onSwitch=\{handleModeChipSwitch\}[^>]+reconfirmCurrentMode=\{reconfirmCurrentMode\}/);
    const bs = bridge.state.get('chat');
    const selectMode = vm.runInNewContext(
      handlerBody + '\nconst onSwitch = handleModeChipSwitch;\n' + switchBody + '\nswitchTo',
      {
        bs, bridge, activeSessionId: sid, ms: bs.modeState, isPlan: true, modeConfirmed: true, activeMode: bs.modeState.mode,
        busy: false, setOpen() {},
      },
    );
    const callsBeforeClick = harness.calls.length;
    await selectMode('plan');
    await tick();
    assert.ok(harness.calls.slice(callsBeforeClick).some((call) => call.cmd === 'get_mode_state'));
    assert.equal(harness.calls.slice(callsBeforeClick).some((call) => call.cmd === 'set_plan_mode_next'), false);
    assert.deepEqual(admitted[1], { message: 'first queued Plan', expectedMode: 'plan' });
    assert.equal(queue()[0]?.text, 'second queued Plan');
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    await tick();
    assert.deepEqual(admitted[2], { message: 'second queued Plan', expectedMode: 'plan' });
    assert.equal(queue().length, 0);
    assert.equal(bridge.state.get('chat').queued.length, includeHeld ? 1 : 0);
    if (includeHeld) assert.equal(bridge.state.get('chat').queued[0]?.unconfirmed, true);
  }

  async function desktopExplicitModeSwitchResumesParkedQueue() {
    for (const targetMode of ['auto', 'yolo']) {
      const harness = createBridgeHarness();
      const { bridge, handlers } = harness;
      const sid = `mode-menu-${targetMode}`;
      let mode = 'plan';
      const admitted = [];
      handlers.get_mode_state = () => ({ mode });
      handlers.set_session_mode = args => {
        mode = args.mode;
        return { state: { mode } };
      };
      handlers.chat = args => {
        if (args.expectedMode !== mode) throw new Error('session_mode_changed');
        admitted.push(args.message);
        return String(admitted.length);
      };
      await bridge.sessions.switchToSession(sid);
      await bridge.chat.sendMessage('running Plan', {}, null, 'plan');
      mode = targetMode;
      await bridge.interaction.syncModeState();
      await bridge.chat.sendMessage('queued next mode', { followUpSessionId: sid }, null, targetMode, {
        steerTarget: bridge.chat.captureSteerTarget(sid),
      });
      mode = 'plan';
      await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
      await tick();
      assert.equal(bridge.state.get('chat').queued[0]?.modeChanged, true);
      await bridge.interaction.setSessionMode(sid, targetMode);
      await tick();
      assert.deepEqual(admitted, ['running Plan', 'queued next mode']);
      assert.equal(bridge.state.get('chat').queued.length, 0);
    }
  }

  async function desktopPendingGuardrailChangeDoesNotInventMode() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const sid = 'guardrail-unconfirmed-mode';
    handlers.get_mode_state = () => { throw new Error('mode read failed'); };
    const guardrail = deferred();
    handlers.set_ask_on_guardrail = () => guardrail.promise;
    await bridge.sessions.switchToSession(sid);
    assert.equal(bridge.state.get('chat').modeState.mode, null);
    const update = bridge.interaction.setAskOnGuardrail(sid, false);
    assert.equal(bridge.state.get('chat').modeState.mode, null);
    guardrail.reject(new Error('guardrail update failed'));
    await update;
    assert.equal(bridge.state.get('chat').modeState.mode, null);
  }

  async function desktopPlanContinueDoesNotConfirmQueuedYolo() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const sid = 'chat-plan-continue-parked-queue';
    let mode = 'plan';
    const admitted = [];
    handlers.list_sessions = () => [{ id: sid, title: 'Plan continuation' }];
    handlers.get_mode_state = () => ({ mode });
    handlers.exit_plan_to_yolo = () => { mode = 'yolo'; return { mode }; };
    handlers.chat = ({ message, expectedMode }) => {
      if (expectedMode !== mode) throw new Error('session_mode_changed');
      admitted.push({ message, expectedMode });
      return String(admitted.length);
    };
    await bridge.lifecycle.init();
    await bridge.sessions.switchToSession(sid);
    await bridge.chat.sendMessage('active Plan', {}, null, 'plan');
    mode = 'yolo';
    await bridge.interaction.syncModeState();
    await bridge.chat.sendMessage('queued YOLO', {}, null, 'yolo');
    mode = 'plan';
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    await tick();
    await harness.emit('chat:tool_end', {
      session_id: sid, id: 'plan-continue-tool', success: false, output: 'Tool unavailable in Plan mode',
    });
    const card = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck');
    assert.ok(card);
    await bridge.interaction.planStuckGo(card.id, sid);
    assert.equal(bridge.state.get('chat').queued[0]?.modeChanged, true,
      'a Plan card action must not confirm a separate parked message');
    assert.equal(admitted.length, 1);

    await bridge.interaction.exitPlanToYolo(sid);
    await tick();
    assert.deepEqual(admitted[1], { message: 'queued YOLO', expectedMode: 'yolo' });
  }

  async function desktopPlanContinueRetainsCardAfterModeRefusal(mode) {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const sid = `chat-plan-continue-refused-${mode}`;
    let activeMode = 'plan';
    let submissions = 0;
    handlers.list_sessions = () => [{ id: sid, title: 'Plan continuation' }];
    handlers.get_mode_state = () => ({ mode: activeMode });
    handlers.exit_plan_to_yolo = () => { activeMode = 'yolo'; return { mode: activeMode }; };
    handlers.set_session_mode = ({ mode: next }) => { activeMode = next; return { mode: activeMode }; };
    handlers.chat = ({ expectedMode }) => {
      assert.equal(expectedMode, mode);
      if (++submissions === 1) {
        activeMode = 'plan';
        throw new Error('session_mode_changed');
      }
      return '17';
    };
    await bridge.lifecycle.init();
    await bridge.sessions.switchToSession(sid);
    await harness.emit('chat:tool_end', {
      session_id: sid, id: 'plan-continue-refused-tool', success: false, output: 'Tool unavailable in Plan mode',
    });
    const card = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck');
    assert.ok(card);
    const go = mode === 'auto' ? bridge.interaction.planStuckGoAuto : bridge.interaction.planStuckGo;
    await go(card.id, sid);
    const refused = bridge.state.get('chat').chatItems.find((item) => item.id === card.id);
    assert.equal(refused.resolved, false);
    assert.equal(refused.submitting, false);
    await go(card.id, sid);
    const accepted = bridge.state.get('chat').chatItems.find((item) => item.id === card.id);
    assert.equal(accepted.resolved, true);
    assert.equal(accepted.submitting, false);
    assert.equal(submissions, 2);
  }

  async function desktopBackgroundReplyUsesNativeSessionMode() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const sid = 'chat-unopened-plan';
    const submissions = [];
    handlers.list_sessions = () => [{ id: sid, title: 'Plan conversation' }];
    handlers.get_mode_state = () => ({ mode: 'plan' });
    handlers.chat = (args) => {
      submissions.push(args);
      if (args.message === 'reply to the Plan session') {
        assert.equal(Object.hasOwn(args, 'expectedMode'), false);
      } else if (args.expectedMode !== 'plan') {
        throw new Error('session_mode_changed');
      }
      return '19';
    };
    await bridge.lifecycle.init();
    const result = await bridge.chat.sendMessageToSession(sid, 'reply to the Plan session');
    assert.equal(result.queued, false);
    assert.equal((await result.completion).ok, true);
    assert.equal(submissions[0].sessionId, sid);
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    await tick();
    const explicit = await bridge.chat.sendMessageToSession(sid, 'explicit Plan reply', null, 'plan');
    assert.equal((await explicit.completion).ok, true);
    assert.equal(submissions[1].expectedMode, 'plan');
    const pending = await bridge.chat.sendMessageToSession(sid, 'queued Plan reply', null, 'plan');
    assert.equal(pending.queued, true);
    await bridge.sessions.switchToSession(sid);
    const item = bridge.state.get('chat').queued.find(entry => entry.text === 'queued Plan reply');
    assert.equal(item.requiredVisibleMode, 'plan');
    assert.equal(await bridge.chat.interruptAndSendQueued(sid, item.id, 'yolo'), false);
    assert.equal(submissions.length, 2, 'a mismatched queue zap must not submit the reply');
    assert.equal(harness.calls.filter(call => call.cmd === 'cancel_generation').length, 0,
      'a mismatched queue zap must not cancel the running turn');
    assert.ok(bridge.state.get('chat').queued.some(entry => entry.id === item.id));
  }

  async function desktopRejectionRestoresItsOwningDraft(errorCode) {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const original = 'chat-origin-mode-mismatch';
    const active = 'chat-active-other-draft';
    let rejectSubmission;
    handlers.get_mode_state = () => ({ mode: 'plan' });
    handlers.chat = () => new Promise((_, reject) => { rejectSubmission = reject; });
    await bridge.sessions.switchToSession(original);
    const submission = bridge.chat.sendMessage('original draft', {}, null, 'plan');
    await tick();
    await bridge.sessions.switchToSession(active);
    bridge.chat.setComposerDraft('separate draft');
    rejectSubmission(new Error(errorCode));
    assert.equal(await submission, 'restored');
    assert.equal(bridge.chat.getComposerDraft(), 'separate draft');
    await bridge.sessions.switchToSession(original);
    assert.equal(bridge.chat.getComposerDraft(), 'original draft');
  }

  async function desktopReplanRequiresVisiblePlanMode() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const session = 'plan-retry-visible-mode';
    const submissions = [];
    let nativeMode = 'plan';
    handlers.get_mode_state = () => ({ mode: nativeMode });
    handlers.chat = (args) => {
      submissions.push(args);
      return String(submissions.length);
    };
    handlers.cancel_generation = () => ({ generation: 1, terminal: true });
    await bridge.sessions.switchToSession(session);
    await harness.emit('chat:tool_end', {
      session_id: session, id: 'plan-retry-tool', success: false, output: 'Tool unavailable in Plan mode',
    });
    const card = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck');
    assert.ok(card, 'the original Plan-stuck card must exist');

    nativeMode = 'yolo';
    await bridge.interaction.syncModeState();
    assert.equal(bridge.state.get('chat').modeState.mode, 'yolo');
    nativeMode = 'plan';
    await bridge.interaction.planStuckReplan(card.id);
    assert.equal(submissions.length, 0, 'visible YOLO must decline even if native Plan could admit the prompt');
    assert.equal(bridge.state.get('chat').chatItems.find((item) => item.id === card.id)?.resolved, false);

    await bridge.interaction.syncModeState();
    await bridge.interaction.planStuckReplan(card.id);
    assert.deepEqual(submissions.map(({ sessionId, expectedMode }) => [sessionId, expectedMode]), [[session, 'plan']]);

    await harness.emit('chat:tool_end', {
      session_id: session, id: 'plan-retry-next-tool', success: false, output: 'Tool unavailable in Plan mode',
    });
    const nextCard = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck' && !item.resolved);
    assert.ok(nextCard, 'the running Plan turn must have a new retry card');
    bridge.chat.setComposerDraft('keep my draft');
    await bridge.interaction.planStuckReplan(nextCard.id);
    assert.equal(submissions.length, 1, 'the generated retry must wait for a fresh admission');
    assert.equal(harness.calls.some((call) => call.cmd === 'steer_chat'), false);
    assert.equal(bridge.chat.getComposerDraft(), 'keep my draft');
    const retry = bridge.state.get('chat').queued.at(-1);
    assert.equal(retry?.expectedMode, 'plan');
    nativeMode = 'yolo';
    await bridge.interaction.syncModeState();
    assert.equal(await bridge.chat.interruptAndSendQueued(session, retry.id, 'yolo'), false);
    assert.equal(await bridge.chat.interruptAndSendQueued(session, retry.id, 'plan'), false);
    assert.equal(harness.calls.some((call) => call.cmd === 'cancel_generation'), false,
      'the lightning action must decline outside Plan before cancelling the active turn');
    assert.equal(bridge.state.get('chat').queued.at(-1)?.id, retry.id);
    assert.equal(submissions.length, 1);
    nativeMode = 'plan';
    await bridge.interaction.syncModeState();
    await harness.emit('chat:done', { session_id: session, status: 'Completed' });
    await tick();
    assert.deepEqual(submissions.map((entry) => entry.expectedMode), ['plan', 'plan']);
  }

  async function desktopQuietHydrationKeepsThePlanRetryCard() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const session = 'scheduled-plan-card-during-load';
    const loading = deferred();
    const loadStarted = deferred();
    handlers.get_mode_state = () => ({ mode: 'plan' });
    await bridge.sessions.switchToSession(session);
    await harness.emit('chat:tool_end', {
      session_id: session, id: 'scheduled-plan-tool', success: false, output: 'Tool unavailable in Plan mode',
    });
    assert.ok(bridge.state.get('chat').chatItems.some((item) => item.type === 'plan_stuck'));

    handlers.load_session = () => {
      loadStarted.resolve();
      return loading.promise;
    };
    const task = { id: 'automation-plan-card', name: 'Plan task', mode: 'agent' };
    const opening = bridge.scheduled.openScheduledRunChat(
      { id: 'run-plan-card', automationId: task.id, sessionId: session, status: 'running', unread: false }, task,
    );
    await loadStarted.promise;
    await harness.emit('chat:done', { session_id: session, generation: 1, status: 'Completed' });
    assert.equal(bridge.state.get('chat').busy, false, 'the turn must finish during the durable load');
    const originalCard = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck');
    assert.equal(originalCard?.resolved, false, 'the retry remains actionable when the turn completes');
    loading.resolve({ metadata: { id: session, title: 'Plan task' }, messages: [], artifacts: [] });
    assert.equal(await opening, true);
    const cards = bridge.state.get('chat').chatItems.filter((item) => item.type === 'plan_stuck');
    assert.equal(cards.length, 1, 'quiet hydration must preserve the retry card exactly once');
    assert.equal(cards[0].resolved, false);
  }

  async function desktopLateReplanRefusalRestoresTheCard() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const original = 'plan-retry-origin';
    const other = 'plan-retry-other';
    const reply = deferred();
    let submission;
    handlers.get_mode_state = () => ({ mode: 'plan' });
    handlers.chat = (args) => {
      submission = args;
      return reply.promise;
    };
    await bridge.sessions.switchToSession(original);
    await harness.emit('chat:tool_end', {
      session_id: original,
      id: 'plan-unavailable-tool',
      success: false,
      output: 'Tool unavailable in Plan mode',
    });
    const card = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck');
    assert.ok(card, 'the Plan-mode tool event must create an actionable card');
    const send = bridge.interaction.planStuckReplan(card.id);
    await tick();
    assert.equal(submission?.sessionId, original, 'replan must reach the originating native session');
    await bridge.sessions.switchToSession(other);
    bridge.chat.setComposerDraft('keep the other draft');
    reply.reject(new Error('session_mode_changed'));
    await send;
    assert.equal(bridge.chat.getComposerDraft(), 'keep the other draft');
    await bridge.sessions.switchToSession(original);
    const restoredCard = bridge.state.get('chat').chatItems.find((item) => item.id === card.id);
    assert.equal(restoredCard?.resolved, false, 'a late refusal must reopen the original card');
    assert.equal(bridge.chat.getComposerDraft(), '');
  }

  async function desktopReviewTransferStaysQueuedAfterModeRefusal() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const sid = 'queued-review-refusal';
    let nativeMode = 'plan';
    const attempts = [];
    handlers.get_mode_state = () => ({ mode: nativeMode });
    handlers.summon_pinvou = () => ({ issues: [{ text: 'Check the fixture' }] });
    handlers.chat = (args) => {
      attempts.push(args);
      // eslint-disable-next-line prefer-promise-reject-errors -- Match the native invoke boundary.
      if (args.expectedMode !== nativeMode) return Promise.reject('session_mode_changed');
      return String(attempts.length);
    };
    await bridge.lifecycle.init();
    await bridge.sessions.switchToSession(sid);
    await bridge.chat.sendMessage('start an existing turn', {}, null, 'plan');
    await bridge.interaction.summonPinvou();
    await tick();
    await bridge.interaction.resolvePinvouReview(
      { issues: ['modify'] }, [{ t: 'fix', text: 'Check the fixture' }],
    );

    const queued = bridge.state.get('chat').queued[0];
    assert.equal(attempts.length, 1, 'the review transfer waits for the running turn');
    assert.equal(queued?.meta?.pinvouTransfer, '品');
    assert.equal(queued.expectedMode, 'plan');
    const { id, payloadText, expectedMode } = queued;

    nativeMode = 'yolo';
    await harness.emit('chat:done', { session_id: sid, status: 'Completed' });
    await tick();

    const queue = bridge.state.get('chat').queued;
    assert.equal(queue.length, 1, 'only the original review transfer remains queued');
    const restored = queue[0];
    assert.equal(attempts.length, 2, 'the review transfer is submitted once when the running turn ends');
    assert.equal(attempts[1].sessionId, sid);
    assert.equal(attempts[1].expectedMode, expectedMode);
    assert.equal(attempts[1].message, payloadText);
    assert.equal(restored.id, id);
    assert.equal(restored.expectedMode, expectedMode);
    assert.equal(restored.payloadText, payloadText);
    assert.equal(restored.meta?.pinvouTransfer, '品');
    assert.equal(restored.modeChanged, true, 'the refused review transfer stays parked for mode confirmation');
  }

  async function desktopBackgroundEventKeepsAnInFlightReviewTransfer() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const original = 'review-transfer-origin';
    const other = 'review-transfer-background';
    const started = deferred();
    const finishSave = deferred();
    const submissions = [];
    let nativeMode = 'plan';
    handlers.get_mode_state = () => ({ mode: nativeMode });
    handlers.summon_pinvou = () => ({ issues: [{ text: 'Check the result' }] });
    handlers.chat = function (args) {
      submissions.push(args);
      if (args.expectedMode !== nativeMode) throw new Error('session_mode_changed');
      return String(submissions.length);
    };
    await bridge.lifecycle.init();
    await bridge.sessions.switchToSession(other);
    await bridge.sessions.switchToSession(original);
    await bridge.interaction.summonPinvou();
    await tick();
    handlers.save_session_pinvou_reviews = () => { started.resolve(); return finishSave.promise; };
    const actions = [{ t: 'fix', text: 'Check the result' }];
    const decisions = { issues: ['modify'] };
    const transfer = bridge.interaction.resolvePinvouReview(decisions, actions);
    await started.promise;
    await harness.emit('chat:done', { session_id: other, generation: 1, status: 'Completed' });
    assert.equal(bridge.state.get('interaction').pinvouModal?.transferPending, true);
    nativeMode = 'yolo';
    finishSave.resolve();
    await transfer;
    const retry = bridge.state.get('interaction').pinvouModal;
    assert.equal(retry?.review.issues[0]?.resolution, 'modify');
    assert.equal(retry.transferPending, false);
    assert.equal(retry.transferDispatching, false);
    assert.ok(retry.transferError);
    await bridge.interaction.syncModeState();
    const retryStarted = deferred();
    const finishRetrySave = deferred();
    handlers.save_session_pinvou_reviews = () => { retryStarted.resolve(); return finishRetrySave.promise; };
    const pinnedRetry = bridge.interaction.resolvePinvouReview(decisions, actions, 'yolo');
    await retryStarted.promise;
    nativeMode = 'plan';
    await bridge.interaction.syncModeState();
    finishRetrySave.resolve();
    await pinnedRetry;
    assert.equal(bridge.state.get('interaction').pinvouModal?.requiresModeConfirmation, true);
    await bridge.interaction.resolvePinvouReview(decisions, actions, 'plan');
    assert.deepEqual(submissions.map(args => [args.sessionId, args.expectedMode]), [
      [original, 'plan'], [original, 'yolo'], [original, 'plan'],
    ]);
    assert.equal(bridge.state.get('interaction').pinvouModal, null);
  }

  async function desktopLateReviewFailureKeepsBothDrafts() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const origin = 'review-transfer-late-failure-origin';
    const other = 'review-transfer-late-failure-other';
    const dispatched = deferred();
    const reply = deferred();
    handlers.get_mode_state = () => ({ mode: 'plan' });
    handlers.summon_pinvou = () => ({
      issues: [{ title: 'Check the result' }], recommendations: [], coverage: [],
    });
    handlers.save_session_pinvou_reviews = () => null;
    handlers.chat = (args) => {
      dispatched.resolve(args);
      return reply.promise;
    };

    await bridge.sessions.switchToSession(origin);
    bridge.chat.setComposerDraft('source draft');
    await bridge.interaction.summonPinvou(null, 'review');
    const transfer = bridge.interaction.resolvePinvouReview(
      { issues: ['modify'] }, [{ t: 'fix', text: 'Check the result' }], 'plan',
    );
    assert.equal((await dispatched.promise).sessionId, origin);
    await bridge.sessions.switchToSession(other);
    bridge.chat.setComposerDraft('separate draft');
    reply.reject(new Error('session_turn_in_progress'));
    await transfer;
    assert.equal(bridge.chat.getComposerDraft(), 'separate draft');
    await bridge.sessions.switchToSession(origin);
    assert.equal(bridge.chat.getComposerDraft(), 'source draft');
  }

  async function desktopReviewCanCloseWhileSavingBeforeDispatch() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const session = 'review-transfer-close';
    const firstSave = deferred();
    const saveStarted = deferred();
    const dispatch = deferred();
    const dispatchStarted = deferred();
    const submissions = [];
    const issue = { text: 'Check the result' };
    handlers.get_mode_state = () => ({ mode: 'plan' });
    handlers.summon_pinvou = () => ({ issues: [{ ...issue }] });
    handlers.chat = (args) => {
      submissions.push(args);
      dispatchStarted.resolve();
      return dispatch.promise;
    };
    await bridge.lifecycle.init();
    await bridge.sessions.switchToSession(session);
    await bridge.interaction.summonPinvou();
    await tick();
    handlers.save_session_pinvou_reviews = (args) => {
      saveStarted.resolve(args);
      return firstSave.promise;
    };
    const decisions = { issues: ['modify'] };
    const actions = [{ t: 'fix', text: issue.text }];
    const closing = bridge.interaction.resolvePinvouReview(decisions, actions, 'plan');
    const saving = await saveStarted.promise;
    assert.equal(saving.sessionId, session);
    assert.equal(saving.reviews[0].review.issues[0].resolution, 'modify');
    const pendingSave = bridge.state.get('interaction').pinvouModal;
    assert.equal(pendingSave?.transferPending, true);
    assert.equal(Boolean(pendingSave?.transferDispatching), false);
    bridge.interaction.dismissPinvouReview();
    assert.equal(bridge.state.get('interaction').pinvouModal, null);
    handlers.save_session_pinvou_reviews = () => {};
    await bridge.interaction.summonPinvou();
    assert.ok(bridge.state.get('interaction').pinvouModal?.review);
    firstSave.resolve();
    await closing;
    assert.equal(submissions.length, 0, 'an intentionally closed review must not dispatch after saving');
    const currentReview = bridge.state.get('interaction').pinvouModal?.review;
    assert.ok(currentReview, 'late save must keep the newer modal');
    assert.equal(currentReview.issues[0].resolution, undefined, 'late save must not change the newer review');

    let notificationFailed = false;
    const unsubscribe = bridge.state.subscribe('interaction', ({ pinvouModal }) => {
      if (pinvouModal?.transferDispatching && !notificationFailed) {
        notificationFailed = true;
        throw new Error('subscriber failed before review dispatch');
      }
    });
    await bridge.interaction.resolvePinvouReview(decisions, actions, 'plan');
    unsubscribe();
    assert.equal(notificationFailed, true);
    assert.equal(submissions.length, 0, 'notification failure must not leave a send running behind an unsent error');
    assert.equal(bridge.state.get('interaction').pinvouModal?.transferError, 'unsent');

    const transferring = bridge.interaction.resolvePinvouReview(decisions, actions, 'plan');
    await dispatchStarted.promise;
    const pendingDispatch = bridge.state.get('interaction').pinvouModal;
    assert.equal(pendingDispatch?.transferPending, true);
    bridge.interaction.dismissPinvouReview();
    assert.equal(bridge.state.get('interaction').pinvouModal?.transferDispatching, true,
      'closing must not discard the review while the send result is still unknown');
    await bridge.interaction.resolvePinvouReview(decisions, actions, 'plan');
    assert.equal(submissions.length, 1, 'a second click while sending must not dispatch twice');
    dispatch.resolve('admitted');
    await transferring;
    assert.equal(bridge.state.get('interaction').pinvouModal, null);
  }

  async function webBackgroundEventKeepsAnInFlightReviewTransfer() {
    const harness = createBridgeHarness(null, {
      bridgeKind: 'web',
      webSupportedCommands: ['web_access_chat', 'web_access_load_session_chunk',
        'web_access_list_sessions', 'summon_pinvou', 'save_session_pinvou_reviews'],
    });
    const { bridge, handlers } = harness;
    const active = 'web-review-active';
    const background = 'web-review-background';
    const save = deferred();
    let snapshot;
    const submissions = [];
    handlers.summon_pinvou = () => ({ issues: [{ text: 'Check the result' }] });
    handlers.web_access_chat = (args) => { submissions.push(args); };
    await bridge.lifecycle.init();
    await bridge.sessions.switchToSession(background);
    await bridge.sessions.switchToSession(active);
    await bridge.interaction.summonPinvou();
    await tick();
    assert.ok(bridge.state.get('interaction').pinvouModal?.review, 'the visible review must be open before transfer');
    handlers.save_session_pinvou_reviews = (args) => {
      snapshot = args;
      return save.promise;
    };
    const transfer = bridge.interaction.resolvePinvouReview(
      { issues: ['modify'] }, [{ t: 'fix', text: 'Check the result' }],
    );
    await tick();
    assert.equal(snapshot?.sessionId, active, 'save the decisions from the visible session');
    await harness.emit('chat:done', { session_id: background, status: 'Completed' });
    assert.equal(bridge.state.get('interaction').pinvouModal?.transferPending, true,
      'background turn projection must keep the visible review pending');
    assert.equal(submissions.length, 0, 'the review must remain unsent while its save is pending');
    save.resolve();
    await transfer;
    assert.deepEqual(submissions.map(({ sessionId }) => sessionId), [active]);
    assert.equal(bridge.state.get('interaction').pinvouModal, null);
  }

  async function webNavigationReopensReplanWithoutRestoringItsPrompt(snapshotUnavailable = false, modeAfterReturn = 'plan') {
    const harness = createBridgeHarness(null, {
      bridgeKind: 'web',
      webSupportedCommands: ['web_access_chat', 'web_access_load_session_chunk',
        'web_access_list_sessions', 'get_mode_state'],
      setTimeout: (callback, delay) => delay === 250 ? setImmediate(callback) : setTimeout(callback, delay),
    });
    const { bridge, handlers, calls } = harness;
    const original = 'web-replan-origin';
    const other = 'web-replan-other';
    const snapshot = deferred();
    let waitingForSnapshot = false;
    let refuseSnapshot = false;
    let currentMode = 'plan';
    handlers.get_mode_state = () => ({ mode: currentMode });
    const sessionChunk = (id) => {
      const bytes = Buffer.from(JSON.stringify({
        metadata: { id, title: id },
        messages: [],
        artifacts: [],
        transcript_revision: 'web-replan-revision',
      }));
      return { download_id: id, offset: 0, total: bytes.length, data_base64: bytes.toString('base64'), eof: true };
    };
    handlers.web_access_load_session_chunk = ({ id }) => {
      if (id === original && refuseSnapshot) throw new Error('snapshot unavailable');
      if (id === original && waitingForSnapshot) return snapshot.promise;
      return sessionChunk(id);
    };
    await bridge.sessions.switchToSession(original);
    bridge.chat.setComposerDraft('keep the original draft');
    await harness.emit('chat:tool_end', {
      session_id: original, id: 'web-plan-tool', success: false, output: 'Tool unavailable in Plan mode',
    });
    const card = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck');
    assert.ok(card, 'the Web Plan-mode tool event must create an actionable card');
    waitingForSnapshot = true;
    const countOriginLoads = () => calls.filter(({ cmd, args }) =>
      cmd === 'web_access_load_session_chunk' && args.id === original).length;
    const initialLoads = countOriginLoads();
    await harness.emit('chat:done', { session_id: original, status: 'Completed' });
    await tick();
    assert.ok(countOriginLoads() > initialLoads, 'the Web bridge must be waiting for the original authority snapshot');
    const sent = bridge.interaction.planStuckReplan(card.id);
    assert.equal(bridge.state.get('chat').chatItems.find((item) => item.id === card.id)?.resolved, true);
    const typed = bridge.chat.sendMessage('ordinary message');
    await bridge.sessions.switchToSession(other);
    bridge.chat.setComposerDraft('keep the other draft');
    waitingForSnapshot = false;
    if (snapshotUnavailable) {
      refuseSnapshot = true;
      snapshot.reject(new Error('snapshot unavailable'));
    } else {
      snapshot.resolve(sessionChunk(original));
    }
    await sent;
    assert.equal(await typed, 'restored', 'regular Web sends must still restore the user text');
    assert.equal(calls.some(({ cmd }) => cmd === 'web_access_chat' || cmd === 'chat'), false);
    assert.equal(bridge.chat.getComposerDraft(), 'keep the other draft');
    refuseSnapshot = false;
    currentMode = modeAfterReturn;
    await bridge.sessions.switchToSession(original);
    assert.equal(bridge.chat.getComposerDraft(), 'keep the original draft\nordinary message');
    const reopened = bridge.state.get('chat').chatItems.find((item) => item.type === 'plan_stuck');
    assert.equal(reopened?.resolved, false, 'the original Web replan card must be available for explicit retry');
    if (modeAfterReturn !== 'plan') {
      assert.equal(bridge.state.get('chat').modeState.mode, modeAfterReturn);
      await bridge.interaction.planStuckReplan(reopened.id);
      assert.equal(calls.some(({ cmd }) => cmd === 'web_access_chat' || cmd === 'chat'), false,
        'returning to a session in a different mode must not dispatch the Plan action');
      currentMode = 'plan';
      await bridge.interaction.syncModeState();
      assert.equal(bridge.state.get('chat').chatItems.find((item) => item.id === reopened.id)?.resolved, false);
    }
    await bridge.interaction.planStuckReplan(reopened.id);
    const retried = calls.filter(({ cmd }) => cmd === 'web_access_chat');
    assert.equal(retried.length, 1, 'the reopened card can dispatch exactly once when explicitly retried');
    assert.equal(retried[0].args.sessionId, original, 'the explicit retry must target the original session');
    assert.equal(bridge.chat.getComposerDraft(), 'keep the original draft\nordinary message');
  }

  async function desktopLightningDoesNotFallBackToItsOldMode() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const sid = 'chat-zap-mode-mismatch';
    let mode = 'plan';
    const submittedModes = [];
    handlers.get_mode_state = () => ({ mode });
    let lastText;
    handlers.chat = ({ expectedMode, message }) => {
      lastText = message;
      submittedModes.push(expectedMode);
      // eslint-disable-next-line prefer-promise-reject-errors -- Tauri rejects with a bare string.
      if (expectedMode !== mode) return Promise.reject('session_mode_changed');
      return String(submittedModes.length);
    };
    handlers.cancel_generation = () => ({ terminal: true, generation: 1 });
    await bridge.sessions.switchToSession(sid);
    await bridge.chat.sendMessage('current turn', {}, null, 'plan');
    mode = 'yolo';
    await bridge.interaction.syncModeState();
    await bridge.chat.sendMessage('queued command', {}, null, 'yolo');
    const queued = bridge.state.get('chat').queued[0];
    assert.equal(await bridge.chat.interruptAndSendQueued(sid, queued.id, 'plan'), false);
    await tick();
    assert.deepEqual(submittedModes, ['plan', 'plan']);
    assert.ok(bridge.state.get('chat').chatItems.some((item) =>
      item.turnErrorNotice && item.text.includes('已保留排队消息')),
    'a refused zap must explain that the queued message is still available');
    assert.equal(bridge.state.get('chat').queued[0]?.id, queued.id);
    assert.equal(bridge.state.get('chat').queued[0].modeChanged, true);
    assert.equal(await bridge.chat.editQueued(sid, queued.id, 'edited queued command'), true);
    await tick();
    const edited = bridge.state.get('chat').queued[0];
    assert.equal(edited.text, 'edited queued command');
    assert.equal(edited.expectedMode, queued.expectedMode);
    assert.equal(edited.modeChanged, true);
    assert.deepEqual(submittedModes, ['plan', 'plan'], 'editing alone must not send the parked item');
    assert.equal(await bridge.chat.interruptAndSendQueued(sid, queued.id, 'yolo'), true);
    assert.equal(lastText, 'edited queued command');
    assert.deepEqual(submittedModes, ['plan', 'plan', 'yolo']);
    assert.equal(bridge.state.get('chat').queued.length, 0);
  }

  async function desktopFailedNonHeadLightningPreservesQueue(removePreceding) {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const sid = 'chat-zap-non-head-mode-mismatch';
    let mode = 'plan';
    const submissions = [];
    const cancel = deferred();
    const cancelStarted = deferred();
    handlers.get_mode_state = () => ({ mode });
    handlers.chat = ({ expectedMode, message }) => {
      submissions.push({ expectedMode, message });
      // eslint-disable-next-line prefer-promise-reject-errors -- Match the native invoke boundary.
      if (expectedMode !== mode) return Promise.reject('session_mode_changed');
      return String(submissions.length);
    };
    handlers.cancel_generation = () => {
      cancelStarted.resolve();
      return cancel.promise;
    };
    await bridge.lifecycle.init();
    await bridge.sessions.switchToSession(sid);
    await bridge.chat.sendMessage('current turn', {}, null, 'plan');
    mode = 'yolo';
    await bridge.interaction.syncModeState();
    await bridge.chat.sendMessage('first in queue', {}, null, 'yolo');
    await bridge.chat.sendMessage('second in queue', {}, null, 'yolo');
    await bridge.chat.sendMessage('third in queue', {}, null, 'yolo');
    const [first, second, third] = bridge.state.get('chat').queued;
    const zap = bridge.chat.interruptAndSendQueued(sid, second.id, 'plan');
    await cancelStarted.promise;
    if (removePreceding) {
      bridge.chat.removeQueued(first.id);
      harness.emit('chat:done', { session_id: sid, generation: 1 });
    }
    cancel.resolve({ terminal: true, generation: 1 });
    assert.equal(await zap, false);
    await tick();
    const expected = [
      { expectedMode: 'plan', message: 'current turn' },
      { expectedMode: 'plan', message: 'second in queue' },
    ];
    if (!removePreceding) expected.push({ expectedMode: 'yolo', message: 'first in queue' });
    assert.deepEqual(submissions, expected);
    const remaining = bridge.state.get('chat').queued;
    assert.deepEqual(Array.from(remaining, item => item.id), [second.id, third.id]);
    assert.equal(remaining[0].modeChanged, true);
  }

  async function desktopMaterializedDraftDoesNotPublishAnUnconfirmedMode() {
    const harness = createBridgeHarness();
    const { bridge, handlers } = harness;
    const submitted = [];
    let confirmMode;
    handlers.create_session = () => ({ id: 'chat-bound-draft-mode' });
    handlers.get_mode_state = () => new Promise((resolve) => { confirmMode = resolve; });
    handlers.chat = ({ expectedMode }) => { submitted.push(expectedMode); };
    bridge.sessions.setDraftWorkspace('D:/fixture-bound');
    assert.equal(bridge.state.get('chat').modeState.mode, 'plan');
    const send = bridge.chat.sendMessage('first bound message', {}, null, 'plan');
    await tick();
    assert.equal(typeof confirmMode, 'function');
    assert.equal(bridge.state.get('chat').modeState.mode, null);
    assert.deepEqual(submitted, []);
    confirmMode({ mode: 'plan' });
    assert.equal(await send, true);
    assert.deepEqual(submitted, ['plan']);

    confirmMode = null;
    const open = bridge.sessions.switchToSession('chat-uncached-plan');
    await tick();
    assert.equal(typeof confirmMode, 'function');
    bridge.chat.prefillComposer('separate draft');
    assert.equal(bridge.state.get('chat').modeState.mode, null);
    confirmMode({ mode: 'plan' });
    await open;
    assert.equal(bridge.state.get('chat').modeState.mode, 'plan');
  }

  return Promise.resolve()
    .then(desktopSendChecksTheDisplayedMode)
    .then(desktopSteerBindsTheCapturedNativeTurn)
    .then(desktopCheckedSteerRecoveryDoesNotResend)
    .then(desktopCheckedDropKeepsChipWhenRecoveryIsFull)
    .then(desktopQueueRefusalPreservesOrderAfterHeldChipSettles)
    .then(desktopCheckedWatchdogUsesLiveQueue)
    .then(desktopDirectModeRefusalWakesOrdinaryQueue)
    .then(desktopQueueIgnoresLateModeAcknowledgments)
    .then(desktopLateRejectionKeepsSuccessorStreaming)
    .then(desktopQueueKeepsStaleHeadDuringModeRefresh)
    .then(desktopQueueResumesInItsConfirmedMode)
    .then(() => desktopQueueResumesInItsConfirmedMode(true))
    .then(desktopExplicitModeSwitchResumesParkedQueue)
    .then(desktopPendingGuardrailChangeDoesNotInventMode)
    .then(desktopPlanContinueDoesNotConfirmQueuedYolo)
    .then(() => desktopPlanContinueRetainsCardAfterModeRefusal('yolo'))
    .then(() => desktopPlanContinueRetainsCardAfterModeRefusal('auto'))
    .then(desktopBackgroundReplyUsesNativeSessionMode)
    .then(() => desktopRejectionRestoresItsOwningDraft('session_mode_changed'))
    .then(() => desktopRejectionRestoresItsOwningDraft('session_turn_in_progress'))
    .then(desktopReplanRequiresVisiblePlanMode)
    .then(desktopQuietHydrationKeepsThePlanRetryCard)
    .then(desktopLateReplanRefusalRestoresTheCard)
    .then(webNavigationReopensReplanWithoutRestoringItsPrompt)
    .then(() => webNavigationReopensReplanWithoutRestoringItsPrompt(true))
    .then(() => webNavigationReopensReplanWithoutRestoringItsPrompt(true, 'yolo'))
    .then(desktopReviewTransferStaysQueuedAfterModeRefusal)
    .then(desktopBackgroundEventKeepsAnInFlightReviewTransfer)
    .then(desktopLateReviewFailureKeepsBothDrafts)
    .then(desktopReviewCanCloseWhileSavingBeforeDispatch)
    .then(webBackgroundEventKeepsAnInFlightReviewTransfer)
    .then(desktopLightningDoesNotFallBackToItsOldMode)
    .then(() => desktopFailedNonHeadLightningPreservesQueue(false))
    .then(() => desktopFailedNonHeadLightningPreservesQueue(true))
    .then(desktopMaterializedDraftDoesNotPublishAnUnconfirmedMode);
};
