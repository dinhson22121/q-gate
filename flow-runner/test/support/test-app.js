import { createServer } from 'node:http';

const SHOP_PAGE = `<!doctype html><html><body>
<label for="qty">Quantity</label><input id="qty" value="1">
<button id="place">Place order</button>
<p id="status"></p>
<script>
document.getElementById('place').addEventListener('click', async () => {
  const quantity = Number(document.getElementById('qty').value);
  await fetch('/api/orders', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ quantity }) });
  document.getElementById('status').textContent = 'Order placed';
});
</script></body></html>`;

const LOGIN_PAGE = `<!doctype html><html><body><form method="post" action="/login">
<label for="user">User</label><input id="user" name="user">
<label for="pass">Password</label><input id="pass" name="pass" type="password">
<button>Sign in</button></form></body></html>`;

const AMBIGUOUS_PAGE = '<!doctype html><html><body><button>Place order</button><button>Place order</button></body></html>';

function send(res, status, contentType, body, headers = {}) {
  res.writeHead(status, { 'content-type': contentType, ...headers });
  res.end(body);
}

async function readJson(req) {
  const chunks = [];
  for await (const chunk of req) {
    chunks.push(chunk);
  }
  return JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
}

export function startRecorder() {
  let hits = 0;
  const server = createServer((req, res) => {
    hits += 1;
    send(res, 200, 'application/javascript', 'window.foreign = true;');
  });
  return new Promise((resolve) => {
    server.listen(0, () => {
      resolve({
        url: `http://localhost:${server.address().port}`,
        hits: () => hits,
        close: () => new Promise((done) => server.close(done)),
      });
    });
  });
}

export function startTestApp({ foreignUrl, bugStock = false }) {
  let stock = 10;
  const server = createServer(async (req, res) => {
    const { pathname } = new URL(req.url, 'http://app.local');
    const routes = {
      'GET /shop': () => send(res, 200, 'text/html', SHOP_PAGE),
      'GET /late': () =>
        send(res, 200, 'text/html', '<h1>Late</h1><p id="p"></p><script>setTimeout(() => { p.textContent = "Old banner"; }, 500)</script>'),
      'GET /motion': () =>
        send(res, 200, 'text/html', '<p id="p"></p><script>p.textContent = matchMedia("(prefers-reduced-motion: reduce)").matches ? "calm" : "moving"</script>'),
      'GET /language': () => send(res, 200, 'text/html', `<p>language ${req.headers['accept-language'] ?? 'missing'}</p>`),
      'GET /login': () => send(res, 200, 'text/html', LOGIN_PAGE),
      'POST /login': () => send(res, 200, 'text/html', '<h1>Welcome</h1>', { 'set-cookie': 'sid=session-5520' }),
      'GET /ambiguous': () => send(res, 200, 'text/html', AMBIGUOUS_PAGE),
      'GET /foreign-resource': () =>
        send(res, 200, 'text/html', `<p>Loaded</p><script src="${foreignUrl}/asset.js"></script>`),
      'GET /leave': () => send(res, 302, 'text/plain', '', { location: `${foreignUrl}/hit` }),
      'GET /api/stock': () => send(res, 200, 'application/json', JSON.stringify({ stock })),
      'GET /api/redirect-out': () => send(res, 302, 'text/plain', '', { location: `${foreignUrl}/hit` }),
      'POST /api/orders': async () => {
        const body = await readJson(req);
        if (!bugStock) {
          stock -= body.quantity;
        }
        send(res, 201, 'application/json', JSON.stringify({ ok: true }));
      },
    };
    const route = routes[`${req.method} ${pathname}`];
    if (route) {
      await route();
      return;
    }
    send(res, 404, 'application/json', '{"error":"not found"}');
  });
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      resolve({
        url: `http://127.0.0.1:${server.address().port}`,
        close: () => new Promise((done) => server.close(done)),
      });
    });
  });
}
