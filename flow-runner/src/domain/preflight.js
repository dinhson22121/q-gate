import { isUiStep } from './flow-rules.js';
import { effectiveRisk, findRiskViolation } from './risk.js';

export function findPreflightProblem(flow, environment) {
  const violation = findRiskViolation(flow.steps, environment.allowedRisk);
  if (violation) {
    return `step "${violation.id}" has risk ${effectiveRisk(violation)}, above allowed_risk ${environment.allowedRisk}`;
  }
  if (flow.steps.some(isUiStep) && !environment.uiBase) {
    return 'environment.ui_url is needed for page steps';
  }
  if (flow.steps.some((step) => step.action.request) && !environment.apiBase && !environment.uiBase) {
    return 'environment.api_url or ui_url is needed for API steps';
  }
  return null;
}
