#!/usr/bin/env node
// 界限等待策略的单元测试（审阅 P2 @4e829551d 的跟进）：冷加载窗口内
// saveNow 必须等到转换器就绪才能投影未落缓存的 DOM 编辑，但不能困守。
// 覆盖三臂：就绪早归、超时按上限归还、失败结算按已结算归还。等待上限
// 到期时间用真实计时器（毫秒级），不引入 fake-timer 依赖。
import assert from 'node:assert/strict';
import test from 'node:test';
import { waitTurndownReady, TURNDOWN_READY_WAIT_MS } from '../src/features/artifacts/markdown-turndown-wait.mjs';

test('returns true as soon as the converter promise settles, well before the cap', async () => {
  const start = Date.now();
  const settled = await waitTurndownReady(
    new Promise((resolve) => {
      setTimeout(() => resolve({}), 15);
    }),
    5000,
  );
  assert.equal(settled, true);
  assert.ok(Date.now() - start < 4000, 'must not wait for the cap when the converter arrives early');
});

test('returns false at the bounded cap when the converter never arrives', async () => {
  const start = Date.now();
  const settled = await waitTurndownReady(new Promise(() => {}), 40);
  const elapsed = Date.now() - start;
  assert.equal(settled, false);
  assert.ok(elapsed >= 35, `timeout must honour the cap (elapsed ${elapsed}ms)`);
  assert.ok(elapsed < 500, `timeout must not overshoot (elapsed ${elapsed}ms)`);
});

test('a failed import settles the wait instead of hanging', async () => {
  const start = Date.now();
  const settled = await waitTurndownReady(Promise.reject(new Error('import failed')), 5000);
  assert.equal(settled, true, 'settled-with-failure counts as settled; the caller re-checks turndown availability');
  assert.ok(Date.now() - start < 4000);
});

test('a missing readiness slot returns false immediately', async () => {
  const start = Date.now();
  assert.equal(await waitTurndownReady(null, 5000), false);
  assert.ok(Date.now() - start < 100);
});

test('the exported cap is the documented two-second bound', () => {
  assert.equal(TURNDOWN_READY_WAIT_MS, 2000);
});
