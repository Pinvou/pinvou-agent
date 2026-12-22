export const PROVIDER_NOTICE_DEFAULT_DURATION_MS = 3200;
export const PROVIDER_NOTICE_WARN_DURATION_MS = 15000;

// Warning notices carry manual keyring-cleanup instructions that must not
// vanish on the short success-toast timer.
export function providerNoticeDurationMs(kind = 'ok') {
  return kind === 'warn'
    ? PROVIDER_NOTICE_WARN_DURATION_MS
    : PROVIDER_NOTICE_DEFAULT_DURATION_MS;
}
