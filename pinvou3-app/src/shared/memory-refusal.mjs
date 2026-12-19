/**
 * ESM surface for shared/memory-refusal.js (classic UMD script consumed by the
 * bridges and by the i18n dictionaries). Both surfaces read the same global
 * object, so the copy and the refusal classifier have one source.
 */
import './memory-refusal.js';

const api = globalThis.PinvouMemoryRefusal;
if (!api) throw new Error('memory-refusal.js did not expose PinvouMemoryRefusal');

export const MEMORY_REFUSAL_COPY = api.copy;
export const classifyMemoryLabelRefusal = api.classifyMemoryLabelRefusal;
export const memoryLabelRefusalKey = api.memoryLabelRefusalKey;
export const memoryLabelRefusalMessage = api.memoryLabelRefusalMessage;
export const unwrapErrorMessage = api.unwrapErrorMessage;
