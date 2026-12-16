export const PASSED = 'passed';
export const FAILED = 'failed';
export const BLOCKED = 'blocked';

const EXIT_CODES = { [PASSED]: 0, [FAILED]: 1, [BLOCKED]: 2 };

export function exitCodeFor(outcome) {
  return EXIT_CODES[outcome];
}
