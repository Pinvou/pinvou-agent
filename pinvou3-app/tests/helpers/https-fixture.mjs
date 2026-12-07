import https from 'node:https';
import { ownServer } from './owned-server.mjs';
// No certificate or key is checked into this repository and none is generated
// here: this fixture owns the https.Server lifecycle and files an 'https'
// receipt, but it cannot complete a TLS handshake until a caller passes
// credentials through createServer(options).
export const createServer = (...args) => ownServer(https.createServer(...args), 'https');
