export const RISKS = ['read_only', 'writes', 'dangerous'];

const METHOD_RISK = { GET: 'read_only', POST: 'writes', PUT: 'writes', PATCH: 'writes', DELETE: 'dangerous' };
const CLICK_MINIMUM_RISK = 'writes';

export function riskRank(risk) {
  return RISKS.indexOf(risk);
}

function derivedRisk(action) {
  if (action.request) {
    return METHOD_RISK[action.request.method];
  }
  if (action.kind === 'click') {
    return CLICK_MINIMUM_RISK;
  }
  return null;
}

export function effectiveRisk(step) {
  const derived = derivedRisk(step.action);
  if (derived === null) {
    return step.risk;
  }
  return riskRank(derived) > riskRank(step.risk) ? derived : step.risk;
}

export function findRiskViolation(steps, allowedRisk) {
  return steps.find((step) => riskRank(effectiveRisk(step)) > riskRank(allowedRisk)) ?? null;
}
