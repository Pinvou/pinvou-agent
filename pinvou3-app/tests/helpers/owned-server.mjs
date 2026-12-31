import { fixtureScope } from './fixture-scope.mjs';

// Idle keep-alive sockets go immediately; anything still in flight (a piped
// file, an SSE/streaming response) is retired after this grace so one stalled
// response cannot consume the whole fixture close deadline.
const CONNECTION_GRACE_MS = 2_000;

// Preserve Node's synchronous close initiation and callback API. The lease
// additionally acknowledges completion and records it for the job postcheck.
export function ownServer(server, kind = 'http') {
  const nativeClose = server.close.bind(server);
  const nativeListen = server.listen.bind(server);
  const sockets = new Set();
  server.on('connection', socket => {
    sockets.add(socket);
    socket.once('close', () => sockets.delete(socket));
  });
  let closing;
  let closeError;
  // The lease path stays memoised: a scope close after an explicit close must
  // not fail, and it must not report ERR_SERVER_NOT_RUNNING as a teardown
  // failure. The public server.close() below keeps Node's own contract.
  const close = () => closing ||= new Promise((resolve, reject) => {
    const grace = setTimeout(() => {
      server.closeAllConnections?.();
      for (const socket of sockets) socket.destroy();
    }, CONNECTION_GRACE_MS);
    grace.unref?.();
    nativeClose(error => {
      clearTimeout(grace);
      closeError = error;
      if (error && error.code !== 'ERR_SERVER_NOT_RUNNING') reject(error);
      else resolve();
    });
    server.closeIdleConnections?.();
  });
  const release = fixtureScope.register({ kind, close, verify: () => !server.listening });
  server.close = callback => {
    if (closing) {
      // Node contract: a second close() reports ERR_SERVER_NOT_RUNNING, and a
      // callback-less repeat close is a no-op that returns the server.
      const error = new Error('Server is not running.');
      error.code = 'ERR_SERVER_NOT_RUNNING';
      if (callback) queueMicrotask(() => callback(error));
      return server;
    }
    close();
    release().then(() => callback?.(closeError), error => {
      if (callback) { callback(error); return; }
      // Emitting 'error' on a server without a listener throws inside this
      // rejection handler and kills the runner with an unattributable stack.
      if (server.listenerCount('error') > 0) server.emit('error', error);
      else {
        console.error(error);
        process.exitCode ||= 1;
      }
    });
    return server;
  };
  server.listen = (...args) => {
    if (closing) throw new Error('a retired fixture server cannot be reused');
    return nativeListen(...args);
  };
  return server;
}
