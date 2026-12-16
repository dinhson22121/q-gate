export async function openApiAdapter(playwrightRequest, { timeoutMs }) {
  const context = await playwrightRequest.newContext({ timeout: timeoutMs });
  return {
    async send(request) {
      const response = await context.fetch(request.url, {
        method: request.method,
        headers: request.headers,
        data: request.body === null ? undefined : JSON.stringify(request.body),
        maxRedirects: 0,
        failOnStatusCode: false,
        timeout: timeoutMs,
      });
      return { status: response.status(), headers: response.headers(), text: await response.text() };
    },
    close: () => context.dispose(),
  };
}
