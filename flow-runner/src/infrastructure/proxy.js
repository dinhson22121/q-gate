const PROXY_VARIABLES = ['HTTP_PROXY', 'http_proxy', 'HTTPS_PROXY', 'https_proxy'];

export function proxyFromEnv(env) {
  const raw = PROXY_VARIABLES.map((name) => env[name]).find(Boolean);
  if (!raw) {
    return null;
  }
  const url = new URL(raw);
  return { server: url.origin, address: url.host, hostname: url.hostname };
}

const PROXY_ERROR_HEADER = 'x-qgate-proxy-error';

/** The proxy marks its own answers, so an app that is down is not mistaken for an app that answers wrongly. */
export function assertFromApp(headers, text) {
  if (headers[PROXY_ERROR_HEADER]) {
    throw new Error(`the app did not answer: ${text.trim()}`);
  }
}

/** Only allowed hosts go to the proxy; the rest go direct, where the resolver rules let no name through. */
export function browserNetworkArgs(allowedHosts, proxy) {
  const known = proxy ? [...allowedHosts, proxy.hostname] : [...allowedHosts];
  const rules = ['MAP * ~NOTFOUND', ...known.map((host) => `EXCLUDE ${host}`)];
  const args = [`--host-resolver-rules=${rules.join(', ')}`];
  return proxy ? [...args, `--proxy-pac-url=${pacUrl(allowedHosts, proxy)}`] : args;
}

function pacUrl(allowedHosts, proxy) {
  const hosts = JSON.stringify([...allowedHosts]);
  const script = `function FindProxyForURL(url, host) {
  return ${hosts}.indexOf(host.toLowerCase()) >= 0 ? "PROXY ${proxy.address}" : "DIRECT";
}`;
  return `data:application/x-ns-proxy-autoconfig;base64,${Buffer.from(script).toString('base64')}`;
}
