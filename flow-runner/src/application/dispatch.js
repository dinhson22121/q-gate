import { isUiStep } from '../domain/flow-rules.js';
import { runApiCall, runWaitUntil } from './api-steps.js';
import { runRemember, runStoredCheck } from './check-steps.js';
import { runUiAction } from './ui-steps.js';

export function dispatch(step, at, ctx) {
  const { action } = step;
  if (isUiStep(step)) {
    return runUiAction(action, ctx);
  }
  switch (action.kind) {
    case 'api_call':
      return runApiCall(action, at, ctx);
    case 'wait_until':
      return runWaitUntil(action, at, ctx);
    case 'remember':
      return runRemember(action, ctx);
    default:
      return runStoredCheck(action.check, ctx);
  }
}
