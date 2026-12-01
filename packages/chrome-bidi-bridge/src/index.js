#!/usr/bin/env node
import http from 'node:http';
import WebSocket, { WebSocketServer } from 'ws';
import { BidiServer } from 'chromium-bidi/out/Default/gen/src/bidiMapper/BidiMapper.js';
import { MapperCdpConnection } from 'chromium-bidi/out/Default/gen/src/cdp/CdpConnection.js';
import { BidiParser } from 'chromium-bidi/out/Default/gen/src/bidiTab/BidiParser.js';

function parseArgs(argv) {
  const opts = {
    listenHost: process.env.LISTEN_HOST || '127.0.0.1',
    listenPort: Number(process.env.LISTEN_PORT || 9233),
    cdpUrl: (process.env.CDP_URL || 'http://127.0.0.1:9223').replace(/\/+$/, ''),
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--listen-host' && i + 1 < argv.length) {
      opts.listenHost = argv[++i];
    } else if (arg === '--listen-port' && i + 1 < argv.length) {
      opts.listenPort = Number(argv[++i]);
    } else if (arg === '--cdp-url' && i + 1 < argv.length) {
      opts.cdpUrl = argv[++i].replace(/\/+$/, '');
    } else if (arg === '--help' || arg === '-h') {
      console.log('Usage: chrome-bidi-bridge [--listen-host 127.0.0.1] [--listen-port 9233] [--cdp-url http://127.0.0.1:9223]');
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  if (!Number.isInteger(opts.listenPort) || opts.listenPort <= 0 || opts.listenPort > 65535) {
    throw new Error(`Invalid listen port: ${opts.listenPort}`);
  }
  return opts;
}

function jsonType(value) {
  if (value === null) return 'null';
  if (Array.isArray(value)) return 'array';
  return typeof value;
}

function parseBidiMessage(raw) {
  let command;
  try {
    command = JSON.parse(raw);
  } catch {
    throw new Error('Cannot parse data as JSON');
  }
  const type = jsonType(command);
  if (type !== 'object') {
    throw new Error(`Expected JSON object but got ${type}`);
  }
  const { id, method, params } = command;
  if (jsonType(id) !== 'number' || !Number.isInteger(id) || id < 0) {
    throw new Error(`Expected unsigned integer id but got ${jsonType(id)}`);
  }
  if (jsonType(method) !== 'string') {
    throw new Error(`Expected string method but got ${jsonType(method)}`);
  }
  if (jsonType(params) !== 'object') {
    throw new Error(`Expected object params but got ${jsonType(params)}`);
  }
  let googChannel = command['goog:channel'];
  if (googChannel !== undefined) {
    if (jsonType(googChannel) !== 'string') {
      throw new Error(`Expected string goog:channel but got ${jsonType(googChannel)}`);
    }
    if (googChannel === '') {
      googChannel = undefined;
    }
  }
  return { id, method, params, 'goog:channel': googChannel };
}

function buildErrorResponse(raw, message) {
  let id;
  try {
    const parsed = JSON.parse(raw);
    if (jsonType(parsed) === 'object' && 'id' in parsed) {
      id = parsed.id;
    }
  } catch {}
  return { type: 'error', id, error: 'invalid argument', message };
}

async function resolveCdpWsUrl(cdpUrl) {
  const res = await fetch(`${cdpUrl}/json/version`, { signal: AbortSignal.timeout(5000) });
  if (!res.ok) {
    throw new Error(`CDP /json/version returned HTTP ${res.status}`);
  }
  const info = await res.json();
  if (!info?.webSocketDebuggerUrl) {
    throw new Error('CDP /json/version response missing webSocketDebuggerUrl');
  }
  return info.webSocketDebuggerUrl;
}

const logger = (type) =>
  type === 'debug:error' ? (...args) => console.error('[bidi]', ...args) : undefined;

const opts = parseArgs(process.argv.slice(2));
const activeCleanups = new Set();

const server = http.createServer((req, res) => {
  if (req.method === 'GET' && req.url === '/status') {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ value: { ready: true, message: 'chrome-bidi-bridge ready' } }));
    return;
  }
  res.writeHead(404);
  res.end('Not found');
});

const wss = new WebSocketServer({
  noServer: true,
  maxPayload: 256 * 1024 * 1024,
  perMessageDeflate: false,
});

server.on('upgrade', (req, socket, head) => {
  const path = (req.url || '/').split('?')[0];
  if (path !== '/' && path !== '/session' && !path.startsWith('/session/')) {
    socket.write('HTTP/1.1 404 Not Found\r\n\r\n');
    socket.destroy();
    return;
  }
  wss.handleUpgrade(req, socket, head, (ws) => {
    wss.emit('connection', ws, req);
  });
});

wss.on('connection', (clientWs) => {
  let closed = false;
  let cdpWs = null;
  let cdpConnection = null;
  let bidiServer = null;
  let onBidiMessage = null;
  let sessionCreated = false;
  let sessionNewId = null;
  const pendingMessages = [];

  const cleanup = () => {
    if (closed) return;
    closed = true;
    activeCleanups.delete(cleanup);
    onBidiMessage = null;
    try { bidiServer?.close(); } catch {}
    try { cdpConnection?.close(); } catch {}
    try {
      if (cdpWs && cdpWs.readyState !== WebSocket.CLOSED && cdpWs.readyState !== WebSocket.CLOSING) {
        cdpWs.close();
      }
    } catch {}
    try {
      if (clientWs.readyState !== WebSocket.CLOSED && clientWs.readyState !== WebSocket.CLOSING) {
        clientWs.close();
      }
    } catch {}
  };

  activeCleanups.add(cleanup);
  clientWs.on('close', cleanup);
  clientWs.on('error', cleanup);

  const dispatchClientRaw = (raw) => {
    if (closed || !onBidiMessage) return;
    try {
      const command = parseBidiMessage(raw);
      // chromium-bidi's SessionProcessor.status() always returns ready:false (designed for
      // chromedriver-managed tabs), which tricks WebDriver BiDi clients like vibium into
      // skipping session.new. Report ready:true until session.new succeeds on this connection.
      if (command.method === 'session.status' && !sessionCreated) {
        const resp = {
          type: 'success',
          id: command.id,
          result: { ready: true, message: 'chrome-bidi-bridge ready' },
        };
        if (command['goog:channel'] !== undefined) {
          resp['goog:channel'] = command['goog:channel'];
        }
        if (clientWs.readyState === WebSocket.OPEN) {
          clientWs.send(JSON.stringify(resp));
        }
        return;
      }
      if (command.method === 'session.new') {
        sessionNewId = command.id;
      }
      void onBidiMessage(command);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      if (clientWs.readyState === WebSocket.OPEN) {
        clientWs.send(JSON.stringify(buildErrorResponse(raw, msg)));
      }
    }
  };

  clientWs.on('message', (data) => {
    const raw = data.toString();
    if (onBidiMessage) {
      dispatchClientRaw(raw);
    } else {
      pendingMessages.push(raw);
    }
  });

  (async () => {
    const cdpWsUrl = await resolveCdpWsUrl(opts.cdpUrl);
    if (closed) return;

    cdpWs = new WebSocket(cdpWsUrl, {
      maxPayload: 256 * 1024 * 1024,
      perMessageDeflate: false,
    });
    await new Promise((resolve, reject) => {
      cdpWs.once('open', resolve);
      cdpWs.once('error', reject);
    });
    if (closed) {
      cdpWs.close();
      return;
    }
    cdpWs.on('close', cleanup);
    cdpWs.on('error', cleanup);

    let onCdpMessage = null;
    cdpWs.on('message', (data) => {
      onCdpMessage?.(data.toString());
    });

    const cdpTransport = {
      setOnMessage(handler) {
        onCdpMessage = handler;
      },
      sendMessage(message) {
        if (!closed && cdpWs.readyState === WebSocket.OPEN) {
          cdpWs.send(message);
        }
      },
      close() {
        onCdpMessage = null;
        if (cdpWs.readyState !== WebSocket.CLOSED && cdpWs.readyState !== WebSocket.CLOSING) {
          cdpWs.close();
        }
      },
    };

    const bidiTransport = {
      setOnMessage(handler) {
        onBidiMessage = handler;
      },
      sendMessage(message) {
        if (sessionNewId !== null && message?.id === sessionNewId && message?.type === 'success') {
          sessionCreated = true;
          sessionNewId = null;
        }
        if (!closed && clientWs.readyState === WebSocket.OPEN) {
          clientWs.send(JSON.stringify(message));
        }
      },
      close() {
        onBidiMessage = null;
        if (clientWs.readyState !== WebSocket.CLOSED && clientWs.readyState !== WebSocket.CLOSING) {
          clientWs.close();
        }
      },
    };

    cdpConnection = new MapperCdpConnection(cdpTransport, logger);
    const browserCdpClient = await cdpConnection.createBrowserSession();
    if (closed) return;

    bidiServer = await BidiServer.createAndStart(
      bidiTransport,
      cdpConnection,
      browserCdpClient,
      '',
      new BidiParser(),
      logger,
    );
    if (closed) {
      bidiServer.close();
      return;
    }

    while (pendingMessages.length > 0 && !closed) {
      dispatchClientRaw(pendingMessages.shift());
    }
  })().catch((err) => {
    console.error('[chrome-bidi-bridge] session setup failed:', err?.message || err);
    if (clientWs.readyState === WebSocket.OPEN) {
      clientWs.close(1011, 'CDP bridge error');
    }
    cleanup();
  });
});

for (const sig of ['SIGINT', 'SIGTERM']) {
  process.on(sig, () => {
    for (const cleanup of [...activeCleanups]) cleanup();
    server.close(() => process.exit(0));
    setTimeout(() => process.exit(0), 500).unref();
  });
}

server.listen(opts.listenPort, opts.listenHost, () => {
  console.log(`chrome-bidi-bridge listening on ws://${opts.listenHost}:${opts.listenPort}/session -> ${opts.cdpUrl}`);
});
