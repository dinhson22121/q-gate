import { createServer, request } from 'node:http';
import { connect } from 'node:net';

/** Knows names no DNS has, so a request that arrives must have come through it. */
export function startTestProxy(targets) {
  const seen = [];
  const portOf = (host) => {
    seen.push(host);
    return targets[host];
  };
  const server = createServer((req, res) => {
    const url = new URL(req.url);
    const port = portOf(url.hostname);
    if (!port) {
      res.writeHead(403).end();
      return;
    }
    const upstream = request({ host: '127.0.0.1', port, method: req.method, path: url.pathname, headers: req.headers }, (answer) => {
      res.writeHead(answer.statusCode, answer.headers);
      answer.pipe(res);
    });
    upstream.on('error', () => {
      res.writeHead(502, { 'x-qgate-proxy-error': '1' }).end(`cannot connect to ${url.host}\n`);
    });
    req.pipe(upstream);
  });
  server.on('connect', (req, socket) => {
    const port = portOf(req.url.split(':')[0]);
    if (!port) {
      socket.end('HTTP/1.1 403 Forbidden\r\n\r\n');
      return;
    }
    const upstream = connect(port, '127.0.0.1', () => {
      socket.write('HTTP/1.1 200 Connection established\r\n\r\n');
      upstream.pipe(socket).pipe(upstream);
    });
    upstream.on('error', () => {
      const message = `cannot connect to ${req.url}\n`;
      socket.end(`HTTP/1.1 502 Bad Gateway\r\nX-Qgate-Proxy-Error: 1\r\nContent-Length: ${message.length}\r\nConnection: close\r\n\r\n${message}`);
    });
    socket.on('error', () => upstream.destroy());
  });
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      resolve({
        url: `http://127.0.0.1:${server.address().port}`,
        seen,
        close: () => new Promise((done) => {
          server.close(done);
          server.closeAllConnections();
        }),
      });
    });
  });
}
