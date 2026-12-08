// A local update feed for smoke, shaped like update.electronjs.org: 204 when there's nothing newer, or JSON naming a
// zip to download. Smoke can't let a download succeed (Squirrel would swap the app under test on quit), so its update
// points at a zip that isn't there, and the step checks that the failure reaches the person.
import { createServer } from 'node:http';

export type FeedMode = 'current' | 'broken';

export interface StubUpdateFeed {
  url: string;
  serve: (mode: FeedMode) => void;
}

export function stubUpdateFeed(): Promise<StubUpdateFeed> {
  let mode: FeedMode = 'current';
  let base = '';
  const server = createServer((req, res) => {
    if (req.url === '/feed' && mode === 'broken') {
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({ url: `${base}/missing.zip`, name: 'Normie 99.0.0', notes: '' }));
      return;
    }
    res.statusCode = req.url === '/feed' ? 204 : 404;
    res.end();
  });
  return new Promise((resolve, reject) => {
    server.listen(0, '127.0.0.1', () => {
      server.unref();
      const address = server.address();
      if (!address || typeof address === 'string') {
        return reject(new Error('the smoke update feed has no port'));
      }
      base = `http://127.0.0.1:${address.port}`;
      resolve({ url: `${base}/feed`, serve: (m) => void (mode = m) });
    });
  });
}
