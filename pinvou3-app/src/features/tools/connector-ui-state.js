// Connector flow-card failure state (feishu / wecom / dingtalk / tmeet).
// Failures are stored as a stable error code so the flow card renders the
// message in the current UI language; the raw backend diagnostic never
// reaches the card (matching the Official repo's PR #442 behavior).

// Code parsing lives in the shared helper so the deferred picker
// localization can consume it without a second extraction; this module is
// its only production consumer today and keeps re-exporting `errorCode` as
// part of its public surface.
import { errorCode } from '../../shared/user-facing-error.js';

// Round-37 F3 (review #455): the install channels' consent-failure marker,
// mirroring `scope::CONSENT_SYNC_FAILURE_MARKER` on the Rust side (both pinned
// by consent_marker_frontend.test.mjs + the Rust emitter pins). Since the
// connect channels grew their own marker below, exactly one JS matcher still
// imports this — the ima connect card, whose backend stays on install-side
// default-off registration — instead of hardcoding the literal, so one-site
// drift cannot survive the pin.
export const CONSENT_SYNC_FAILURE_MARKER =
  'persisting their default-off consent state failed';

// feat/connector-connect-grants-enable: the CONNECT channel's twin marker,
// mirroring `scope::CONNECT_CONSENT_SYNC_FAILURE_MARKER`. The CLI connector
// connect flow records an ENABLE grant, so its persist failure is fail-closed
// (nothing was exposed; the connector stays off until reconnect) — the store
// cards must key it to its own `connect_consent_persist_failed` copy, not the
// install channels' "turn it off" guidance.
export const CONNECT_CONSENT_SYNC_FAILURE_MARKER =
  "persisting the connector's connect-enabled consent failed";

// Round-9 review P2: the COMMIT stage's twin marker, mirroring
// `scope::CONNECT_GRANT_COMMIT_FAILURE_MARKER`. A relied-upon grant's
// token-clearing commit that fails to persist leaves the standing grant +
// ledger effective — the connector REMAINS enabled — so this class keys to
// its own "stays enabled — reconnect to secure it" copy and must NOT latch
// the consent-failure banner (the enabled banner is accurate here, unlike
// the fail-closed persist failure above).
export const CONNECT_GRANT_COMMIT_FAILURE_MARKER =
  "finalizing the connector's connect-enabled consent failed";

// Fallback code per flow step when the backend did not attach a code. The map
// covers the flow card's whole step vocabulary: `runtime` / `connect` cannot
// fail today (nothing runs while only those steps are active), but the total
// mapping keeps future failure points on a specific message instead of the
// generic `unknown` copy.
const STEP_ERROR_CODES = {
  runtime: 'runtime_prepare_failed',
  cli: 'cli_install_failed',
  connect: 'auth_start_failed',
  register: 'registration_failed',
  authorize: 'auth_failed',
  qr: 'auth_failed',
};

function connectorErrorCodeForStep(step) {
  return STEP_ERROR_CODES[String(step || '').trim().toLowerCase()] || 'unknown';
}

function connectorFailure(value, step) {
  return {
    errorCode: errorCode(value) || connectorErrorCodeForStep(step),
  };
}

// Own-key lookup for the flow card's copy. A bare `errors[code]` would resolve
// Object.prototype members (`constructor`, `toString`, `valueOf` all pass the
// snake_case pattern) to inherited functions — truthy, and crashing React when
// rendered. Codes only ever come from this repo's emitters today; this keeps
// the render safe if a future source ever forwards an outside string.
function connectorErrorCopy(errors, code) {
  // biome-ignore lint/suspicious/noPrototypeBuiltins: Safari 14 floor; Object.hasOwn is unavailable and this call is already the safe form
  if (!errors || typeof code !== 'string' || !Object.prototype.hasOwnProperty.call(errors, code)) return '';
  const copy = errors[code];
  return typeof copy === 'string' ? copy : '';
}

// 后端阶段 → 前端流程步的映射：authorize 失败发生在二维码已出之后，仍把
// 卡片标红在 qr 步；register 阶段只有从 qr 步进入的才回 qr（直接 connect
// 的注册失败标 connect）——删掉这段映射注释曾让下一个读者以为可以简化成
// 直通（round-10 审：恢复 load-bearing 说明）。
function connectorUiStep(flow, phase) {
  const active = String((flow && flow.active) || '').trim().toLowerCase();
  const normalizedPhase = String(phase || '').trim().toLowerCase();
  if (normalizedPhase === 'authorize') return 'qr';
  if (normalizedPhase === 'register') return active === 'qr' ? 'qr' : 'connect';
  if (['runtime', 'cli', 'connect', 'qr'].includes(normalizedPhase)) return normalizedPhase;
  return active || 'cli';
}

function applyConnectorFailure(flow, value, phase) {
  const current = flow || { steps: {} };
  const step = connectorUiStep(current, phase);
  return {
    ...current,
    phase: 'error',
    ...connectorFailure(value, phase || step),
    steps: { ...current.steps, [step]: 'error' },
  };
}

/**
 * 释放共享忙碌槽位：只释放属于自己的那次操作。
 *
 * 连接器的完成/失败事件是**异步**送达的，期间用户完全可能已经收起了本连接器的
 * 登录弹窗（收起不取消后台流程）并发起了另一个工具操作，此时 busyId 已经易主。
 * 无条件 `setBusyId(null)` 会把别人未完成的忙碌态一并抹掉：按钮只按
 * `busyId === tool.backendId` 判断禁用，于是正在跑的安装/卸载/导入会提前放闸，
 * 可以被重复触发。
 *
 * 用法：`setBusyId(busy => releaseBusy(busy, 'wecom'))`。
 */
function releaseBusy(busyId, toolId) {
  return busyId === toolId ? null : busyId;
}

export { applyConnectorFailure, connectorErrorCopy, connectorErrorCodeForStep, connectorFailure, connectorUiStep, errorCode, releaseBusy };
