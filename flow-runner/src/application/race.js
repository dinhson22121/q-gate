import { BLOCKED } from '../domain/outcome.js';

export const INTERRUPTED = Object.freeze({
  outcome: BLOCKED,
  message: 'run was stopped before this step finished',
  evidence: [],
});

export function untilAborted(work, signal) {
  if (signal.aborted) {
    return Promise.resolve(INTERRUPTED);
  }
  let onAbort = null;
  const aborted = new Promise((resolve) => {
    onAbort = () => resolve(INTERRUPTED);
    signal.addEventListener('abort', onAbort, { once: true });
  });
  return Promise.race([work, aborted]).finally(() => signal.removeEventListener('abort', onAbort));
}
