// Updates from GitHub Releases. Squirrel.Mac (Electron's autoUpdater) downloads the release's zip in the background and
// swaps the app on the next quit, and only accepts a build signed by the same Developer ID as the one running.
// update.electronjs.org turns the public repo's Releases into the feed Squirrel reads, so there's no server of our own.
import { app, autoUpdater } from 'electron';
import type { UpdateState } from '../core/types';
import { errorMessage } from '../core/errors';

const REPO = 'xchrisbailey/normie';
/** A first check soon after launch, without competing with startup, then a few times a day. */
const FIRST_CHECK_MS = 30_000;
const CHECK_EVERY_MS = 4 * 60 * 60_000;

export interface Updater {
  state: () => UpdateState;
  /** Check now. Resolves when the check settles: up to date, downloaded and ready, or failed. */
  check: () => Promise<UpdateState>;
  /** Quit and install the downloaded update; false when there isn't one. */
  install: () => boolean;
}

/**
 * `feed` overrides update.electronjs.org (NORMIE_UPDATE_FEED, for smoke). Without it, only a release build in an
 * Applications folder updates. A build from source is signed with another certificate (or ad-hoc), so Squirrel would
 * download every release only to refuse it; a dev build would replace Electron itself. And Squirrel can't replace an
 * app running from the DMG, or a copy macOS moved aside to open it (App Translocation).
 */
export function startUpdates(opts: {
  feed?: string;
  release: boolean;
  background: boolean;
  onState: (s: UpdateState) => void;
  beforeInstall: () => void;
}): Updater {
  let state: UpdateState = { type: 'idle' };
  const set = (s: UpdateState) => {
    state = s;
    opts.onState(s);
  };
  let waiters: Array<(s: UpdateState) => void> = [];
  const settle = (s: UpdateState) => {
    set(s);
    const done = waiters;
    waiters = [];
    for (const w of done) {
      w(s);
    }
  };

  const off: UpdateState | undefined = opts.feed
    ? undefined
    : !app.isPackaged || !opts.release
      ? { type: 'off', reason: 'source' }
      : !app.isInApplicationsFolder()
        ? { type: 'off', reason: 'location' }
        : undefined;
  if (off) {
    set(off);
    return { state: () => state, check: () => Promise.resolve(state), install: () => false };
  }

  autoUpdater.on('checking-for-update', () => set({ type: 'checking' }));
  autoUpdater.on('update-not-available', () => settle({ type: 'current', version: app.getVersion() }));
  // Squirrel says nothing about the new version until it has downloaded it, so a check waits for the download.
  autoUpdater.on('update-available', () => set({ type: 'downloading' }));
  autoUpdater.on('update-downloaded', (_e, _notes, name: string) => settle({ type: 'ready', name: name || 'A new version' }));
  autoUpdater.on('error', (error) => settle({ type: 'error', message: errorMessage(error) }));
  autoUpdater.setFeedURL({ url: opts.feed ?? `https://update.electronjs.org/${REPO}/darwin-${process.arch}/${app.getVersion()}` });

  const check = () =>
    new Promise<UpdateState>((resolve) => {
      // Waiting to be installed: checking again would only fetch it again.
      if (state.type === 'ready') {
        resolve(state);
        return;
      }
      waiters.push(resolve);
      if (state.type !== 'checking' && state.type !== 'downloading') {
        autoUpdater.checkForUpdates();
      }
    });

  if (opts.background) {
    setTimeout(() => {
      void check();
      setInterval(() => void check(), CHECK_EVERY_MS).unref();
    }, FIRST_CHECK_MS).unref();
  }

  return {
    state: () => state,
    check,
    install: () => {
      if (state.type !== 'ready') {
        return false;
      }
      opts.beforeInstall();
      autoUpdater.quitAndInstall();
      return true;
    },
  };
}
