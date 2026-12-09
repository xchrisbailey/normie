// ImapProvider over a localhost TCP mock IMAP server: tests real ImapFlow locking, refresh, and socket timeouts.
import net from 'node:net';
import { afterEach, describe, expect, it } from 'vitest';
import { sleep } from '../src/core/sleep';
import { ImapProvider } from '../src/sync/imap-provider';

interface MockMsg {
  uid: number;
  seq: number;
  modseq: number;
  subject: string;
  flags: Array<string>;
  labels: Array<string>;
}

class LocalImapServer {
  private server: net.Server;
  private sockets = new Set<net.Socket>();
  commands: Array<string> = [];
  mailboxes = new Map<string, { role: string; uidNext: number; highestModseq: number; messages: Array<MockMsg> }>();
  hangOnNextCommand = false;

  constructor(initialBoxes: Array<{ path: string; role: string; messages?: Array<MockMsg> }>) {
    for (const b of initialBoxes) {
      const msgs = b.messages ?? [];
      const maxUid = msgs.reduce((m, x) => Math.max(m, x.uid), 0);
      const maxMod = msgs.reduce((m, x) => Math.max(m, x.modseq), 100);
      this.mailboxes.set(b.path, { role: b.role, uidNext: maxUid + 1, highestModseq: maxMod, messages: msgs });
    }
    this.server = net.createServer((sock) => {
      this.sockets.add(sock);
      let selected = 'INBOX';
      sock.write('* OK [CAPABILITY IMAP4rev1 SPECIAL-USE CONDSTORE X-GM-EXT-1 IDLE] Mock ready\r\n');
      let buf = '';
      sock.on('data', (chunk) => {
        buf += chunk.toString('utf8');
        for (;;) {
          const i = buf.indexOf('\r\n');
          if (i === -1) {
            break;
          }
          const line = buf.slice(0, i);
          buf = buf.slice(i + 2);
          this.commands.push(line);
          if (this.hangOnNextCommand) {
            continue;
          }
          selected = this.handle(sock, line, selected);
        }
      });
      sock.on('close', () => this.sockets.delete(sock));
      sock.on('error', () => {});
    });
  }

  private handle(sock: net.Socket, line: string, selected: string): string {
    const sp = line.indexOf(' ');
    if (sp === -1) {
      return selected;
    }
    const tag = line.slice(0, sp);
    const rest = line.slice(sp + 1);
    const upper = rest.toUpperCase();

    if (upper.startsWith('CAPABILITY')) {
      sock.write('* CAPABILITY IMAP4rev1 SPECIAL-USE CONDSTORE X-GM-EXT-1 IDLE\r\n');
      sock.write(`${tag} OK CAPABILITY completed\r\n`);
    } else if (upper.startsWith('LOGIN ')) {
      sock.write(`${tag} OK [CAPABILITY IMAP4rev1 SPECIAL-USE CONDSTORE X-GM-EXT-1 IDLE] Logged in\r\n`);
    } else if (upper.startsWith('LIST ')) {
      if (rest.includes('"" ""')) {
        sock.write('* LIST (\\Noselect) "/" ""\r\n');
      } else {
        for (const [path, info] of this.mailboxes) {
          if (rest.includes('"" "*"') || rest.includes(path)) {
            const flag = info.role ? ` ${info.role}` : '';
            sock.write(`* LIST (\\HasNoChildren${flag}) "/" "${path}"\r\n`);
          }
        }
      }
      sock.write(`${tag} OK LIST completed\r\n`);
    } else if (upper.startsWith('EXAMINE ') || upper.startsWith('SELECT ')) {
      const ro = upper.startsWith('EXAMINE ');
      const target = [...this.mailboxes.keys()].find((p) => rest.includes(p)) ?? selected;
      const box = this.mailboxes.get(target)!;
      sock.write('* FLAGS (\\Answered \\Flagged \\Draft \\Deleted \\Seen)\r\n');
      sock.write('* OK [PERMANENTFLAGS (\\Answered \\Flagged \\Draft \\Seen \\*)] Flags permitted.\r\n');
      sock.write(`* ${box.messages.length} EXISTS\r\n`);
      sock.write('* 0 RECENT\r\n');
      sock.write('* OK [UIDVALIDITY 1] UIDs valid\r\n');
      sock.write(`* OK [UIDNEXT ${box.uidNext}] Predicted next UID\r\n`);
      sock.write(`* OK [HIGHESTMODSEQ ${box.highestModseq}] Highest\r\n`);
      sock.write(`${tag} OK [${ro ? 'READ-ONLY' : 'READ-WRITE'}] ${ro ? 'EXAMINE' : 'SELECT'} completed\r\n`);
      return target;
    } else if (upper.startsWith('UID SEARCH ')) {
      const box = this.mailboxes.get(selected)!;
      const uidMatch = /UID (\d+):(\*|\d+)/i.exec(rest);
      let matched = box.messages;
      if (uidMatch) {
        const min = Number(uidMatch[1]);
        const max = uidMatch[2] === '*' ? Infinity : Number(uidMatch[2]);
        matched = matched.filter((m) => m.uid >= min && m.uid <= max);
      }
      sock.write(`* SEARCH${matched.length ? ` ${matched.map((m) => m.uid).join(' ')}` : ''}\r\n`);
      sock.write(`${tag} OK SEARCH completed\r\n`);
    } else if (upper.startsWith('UID FETCH ')) {
      const box = this.mailboxes.get(selected)!;
      const range = /^UID FETCH ([^\s]+) /i.exec(rest)?.[1] ?? '';
      let uids: Array<number>;
      if (range.includes(':')) {
        const [a, b] = range.split(':');
        const min = Number(a);
        const max = b === '*' ? Infinity : Number(b);
        uids = box.messages.filter((x) => x.uid >= min && x.uid <= max).map((x) => x.uid);
      } else {
        uids = range.split(',').map(Number);
      }
      const changedSince = /CHANGEDSINCE \((\d+)\)/i.exec(rest);
      const sinceModseq = changedSince ? Number(changedSince[1]) : 0;
      for (const msg of box.messages) {
        if (!uids.includes(msg.uid)) {
          continue;
        }
        if (sinceModseq && msg.modseq <= sinceModseq) {
          continue;
        }
        const env = `("Mon, 7 Dec 2026 12:00:00 +0000" "${msg.subject}" (("S" NIL "s" "example.com")) (("S" NIL "s" "example.com")) (("S" NIL "s" "example.com")) ((NIL NIL "me" "example.com")) NIL NIL NIL "<m${msg.uid}@example.com>")`;
        const labels = msg.labels.join(' ');
        const flags = msg.flags.join(' ');
        sock.write(
          `* ${msg.seq} FETCH (UID ${msg.uid} MODSEQ (${msg.modseq}) FLAGS (${flags}) X-GM-LABELS (${labels}) X-GM-MSGID ${msg.uid} X-GM-THRID ${msg.uid} INTERNALDATE "07-Dec-2026 12:00:00 +0000" ENVELOPE ${env})\r\n`,
        );
      }
      sock.write(`${tag} OK FETCH completed\r\n`);
    } else if (upper.startsWith('LOGOUT')) {
      sock.write('* BYE Logging out\r\n');
      sock.write(`${tag} OK LOGOUT completed\r\n`);
      sock.end();
    } else {
      sock.write(`${tag} OK done\r\n`);
    }
    return selected;
  }

  async listen(): Promise<number> {
    await new Promise<void>((resolve) => {
      this.server.listen(0, '127.0.0.1', resolve);
    });
    const addr = this.server.address();
    if (!addr || typeof addr === 'string') {
      throw new Error('unexpected address');
    }
    return addr.port;
  }

  deliver(path: string, subject: string) {
    const box = this.mailboxes.get(path)!;
    const uid = box.uidNext++;
    box.highestModseq++;
    box.messages.push({ uid, seq: box.messages.length + 1, modseq: box.highestModseq, subject, flags: [], labels: [String.raw`\Inbox`] });
    return uid;
  }

  setFlags(path: string, uid: number, flags: Array<string>) {
    const box = this.mailboxes.get(path)!;
    const msg = box.messages.find((m) => m.uid === uid)!;
    msg.flags = flags;
    msg.modseq = ++box.highestModseq;
  }

  async close() {
    for (const s of this.sockets) {
      s.destroy();
    }
    await new Promise<void>((resolve) => {
      this.server.close(() => resolve());
    });
  }
}

let server: LocalImapServer | undefined;
let provider: ImapProvider | undefined;

afterEach(async () => {
  await Promise.race([provider?.close().catch(() => {}), sleep(200)]);
  await server?.close();
  provider = undefined;
  server = undefined;
});

const windowStart = Date.UTC(2026, 0, 1);

describe('ImapProvider changes refresh and timeouts', () => {
  it('picks up new mail and flag changes when the same mailbox stays selected', async () => {
    server = new LocalImapServer([
      {
        path: '[Gmail]/All Mail',
        role: String.raw`\All`,
        messages: [{ uid: 1, seq: 1, modseq: 100, subject: 'One', flags: [], labels: [String.raw`\Inbox`] }],
      },
    ]);
    const port = await server.listen();
    provider = new ImapProvider({ host: '127.0.0.1', port, security: 'none', user: 'me@example.com', password: 'pw', savesSent: true });
    await provider.connect();
    await provider.listMailboxes();

    const cs1 = await provider.changes('[Gmail]/All Mail', null, { windowStart });
    expect(cs1.headers.map((h) => h.uid)).toEqual([1]);

    // Server receives UID 2 and UID 1 gains \Seen while [Gmail]/All Mail remains selected on the command connection.
    server.setFlags('[Gmail]/All Mail', 1, [String.raw`\Seen`]);
    const uid2 = server.deliver('[Gmail]/All Mail', 'Two');
    const before = server.commands.length;

    const cs2 = await provider.changes('[Gmail]/All Mail', cs1.state, { windowStart });
    const cmds = server.commands.slice(before);

    expect(cmds.some((c) => /EXAMINE/i.test(c))).toBe(true);
    expect(cs2.headers.map((h) => h.uid)).toContain(uid2);
    expect(cs2.flagChanges).toEqual([{ uid: 1, flags: [String.raw`\Seen`], labels: [String.raw`\Inbox`] }]);
    expect(cs2.state.uidNext).toBe(3);
  });

  it('sends only one EXAMINE per changes() call when switching mailboxes', async () => {
    server = new LocalImapServer([
      { path: 'INBOX', role: String.raw`\Inbox`, messages: [{ uid: 1, seq: 1, modseq: 100, subject: 'In', flags: [], labels: [] }] },
      { path: 'Sent', role: String.raw`\Sent`, messages: [{ uid: 1, seq: 1, modseq: 100, subject: 'Out', flags: [], labels: [] }] },
    ]);
    const port = await server.listen();
    provider = new ImapProvider({ host: '127.0.0.1', port, security: 'none', user: 'me@example.com', password: 'pw', savesSent: false });
    await provider.connect();
    await provider.listMailboxes();

    const countExamines = async (fn: () => Promise<object>) => {
      const before = server!.commands.length;
      await fn();
      return server!.commands.slice(before).filter((c) => /EXAMINE/i.test(c)).length;
    };

    const csInbox = await provider.changes('INBOX', null, { windowStart });
    expect(await countExamines(() => provider!.changes('Sent', null, { windowStart }))).toBe(1);
    expect(await countExamines(() => provider!.changes('INBOX', csInbox.state, { windowStart }))).toBe(1);
  });

  it('times out promptly on a half-open socket instead of hanging for minutes', async () => {
    server = new LocalImapServer([
      {
        path: '[Gmail]/All Mail',
        role: String.raw`\All`,
        messages: [{ uid: 1, seq: 1, modseq: 100, subject: 'One', flags: [], labels: [String.raw`\Inbox`] }],
      },
    ]);
    const port = await server.listen();
    const cfg = {
      host: '127.0.0.1',
      port,
      security: 'none' as const,
      user: 'me@example.com',
      password: 'pw',
      savesSent: true,
      socketTimeoutMs: 250,
    };
    provider = new ImapProvider(cfg);
    await provider.connect();
    await provider.listMailboxes();
    const cs1 = await provider.changes('[Gmail]/All Mail', null, { windowStart });

    server.hangOnNextCommand = true;
    const outcome = await Promise.race([
      provider
        .changes('[Gmail]/All Mail', cs1.state, { windowStart })
        .then(() => 'resolved')
        .catch(() => 'rejected'),
      sleep(1500).then(() => 'hung'),
    ]);
    expect(outcome).toBe('rejected');
  });
});
