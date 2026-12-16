export async function pollUntil({ attempt, timeoutMs, intervalMs, clock }) {
  const deadline = clock.now() + timeoutMs;
  let attempts = 0;
  let anyResponse = false;
  for (;;) {
    attempts += 1;
    const last = await attempt();
    anyResponse = anyResponse || last.responded;
    if (last.matched) {
      return { matched: true, attempts, anyResponse, last };
    }
    const remaining = deadline - clock.now();
    if (remaining <= 0) {
      return { matched: false, attempts, anyResponse, last };
    }
    await clock.sleep(Math.min(intervalMs, remaining));
  }
}
