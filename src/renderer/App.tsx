import { flushSync } from 'react-dom';
import { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { DraftSummary, LabelSet, OutgoingMessage, ScheduledSummary, ThreadAction, ThreadMessage, ThreadRow } from '../core/types';
import type { ComposerHandle, ComposeStart, Identity } from './Composer';
import { expected } from '../core/errors';
import { logError, warn } from '../core/log';
import { planReply } from '../core/reply';
import type { ReplyKind } from '../core/reply';
import { AccountBar, EmptyState, useAccounts } from './AccountBar';
import type { CoreClient } from './core-client';
import { DevOverlay } from './DevOverlay';
import { isHtmlElement } from './dom';
import { RowOverrides } from './row-overrides';
import { actionItems, keyLabel } from './commands/palette';
import type { PaletteItem } from './commands/palette';
import { ACTIONS, isActionId } from './commands/registry';
import { Palette } from './Palette';
import type { FrameHandle } from './MailFrame';
import { blockedMessages, Reader } from './Reader';
import { SyncBadge } from './SyncBadge';
import { UpdateBadge, updateNote } from './UpdateBadge';
import { ThreadCache } from './thread-cache';
import { toNotify } from './notify';
import { KeyHelp } from './KeyHelp';
import { chooseTheme, useTheme, useThemes } from './theme';
import type { ColorMode } from '../core/vscode-theme';
import { WhenPicker } from './WhenPicker';
import { describeWhen } from '../core/when';
import { splitSummaries, splitsFrom } from './splits';
import { Header } from './Header';
import { Panel } from './Panel';
import { SearchChip, SearchPanel } from './SearchPanel';
import { SettingsPanel } from './SettingsPanel';
import type { SettingsTab } from './SettingsPanel';
import { note, Toasts, useProblems } from './Toasts';
import { ThreadList } from './ThreadList';
import { hour12, prefsNow, usePrefs } from './prefs';
import { MARK_READ_DELAY_MS } from '../core/prefs';
import { ListEmpty } from './ListEmpty';
import type { ActionRunner } from './ActionTip';
import { useKeymap, useKeys, useSnippets, useSplitsFile } from './useKeys';
import type { Handlers } from './useKeys';

const PREFETCH = 3;

/** A triage action that z can take back. */
interface UndoEntry {
  key: string;
  prev: ThreadRow;
  ids: Promise<Array<number>>;
  after?: ThreadAction;
}

/** Opening a Thread marks it read: an override of its row. */
const markedRead = (r: ThreadRow): ThreadRow => ({ ...r, unread: false });

export function App({ corePromise }: { corePromise: Promise<CoreClient> }) {
  const [core, setCore] = useState<CoreClient | null>(null);
  useEffect(() => void corePromise.then(setCore), [corePromise]);
  return <Inbox core={core} />;
}

const SNAPSHOT_ROWS = 60;
/** Loaded on first use, so the composer costs nothing at launch. */
const Composer = lazy(() => import('./Composer'));
/** Each composer start gets its own key, so opening a draft while composing starts fresh. */
const composeKeys = new WeakMap<ComposeStart, number>();
let nextComposeKey = 0;
const composeKey = (s: ComposeStart) => composeKeys.get(s) ?? (composeKeys.set(s, ++nextComposeKey), nextComposeKey);

const LABEL_ITEM = 'label:';
const DRAFT_ITEM = 'draft:';
/** One color per Account, for the marker on each row. */
const ACCOUNT_COLORS = ['blue', 'green', 'peach', 'pink', 'teal', 'yellow', 'mauve', 'maroon', 'sapphire'].map((c) => `var(--${c})`);
const SNIPPET_ITEM = 'snippet:';
const SCHEDULED_ITEM = 'scheduled:';
const THEME_ITEM = 'theme:';
const COLOR_MODE_LABEL: Record<ColorMode, string> = { system: 'System', light: 'Light', dark: 'Dark' };

/** Each Account's Labels, fetched once and again whenever the core says they changed. */
function useLabels(core: CoreClient | null) {
  const [labels, setLabels] = useState(new Map<string, LabelSet>());
  const accounts = useAccounts();
  useEffect(() => {
    if (!core) {
      return;
    }
    const load = (id: string) => void core.labels(id).then((l) => setLabels((m) => new Map(m).set(id, l)));
    const ids = window.normie.fake ? ['fake:me@example.com'] : (accounts ?? []).map((a) => a.id);
    ids.forEach(load);
    return core.onNotice((n) => {
      if (n.type === 'labels-changed') {
        load(n.accountId);
      }
    });
  }, [core, accounts]);
  return labels;
}

/** What the search panel and the header chip show of a search. */
function searchState(s: { query: string; results: Array<ThreadRow>; server?: 'searching' | 'done' }) {
  return { query: s.query, count: s.results.length, server: s.server };
}

function Inbox({ core }: { core: CoreClient | null }) {
  // The first frame draws the last Split from the snapshot; the core's rows replace it as soon as they arrive.
  // Every Account's Inbox Threads, interleaved by date (the Unified Inbox)…
  const [allRows, setAllRows] = useState<Array<ThreadRow>>(() => window.normie.snapshot() ?? []);
  const accounts = useAccounts();
  /** Accounts in order, for the per-Account Splits, 1–9 and the row markers: the Account list, else those in the rows. */
  const accountOrder = useMemo(
    () => (accounts?.length ? accounts.map((a) => a.id) : [...new Set(allRows.map((r) => r.accountId))].sort()),
    [accounts, allRows],
  );
  const accountName = useCallback((id: string) => accounts?.find((a) => a.id === id)?.email ?? id, [accounts]);
  // …split into tabs by local rules; the rows shown are the open Split's (Tab and Shift-Tab, 1–9 for an Account).
  const splitsFile = useSplitsFile();
  const { splits, problems: splitProblems } = useMemo(() => {
    const parsed = splitsFrom(
      splitsFile.file,
      accountOrder.map((id) => ({ id, name: accountName(id) })),
    );
    const problems = splitsFile.error ? [splitsFile.error] : parsed.problems;
    for (const p of problems) {
      warn(`[splits] ${p}`);
    }
    return { splits: parsed.splits, problems };
  }, [splitsFile, accountOrder, accountName]);
  const [splitId, setSplitId] = useState('inbox');
  const split = splits.find((s) => s.id === splitId) ?? expected(splits[0], 'a Split');
  const filterOf = useCallback((list: Array<ThreadRow>) => list.filter(split.match), [split]);
  /**
   * Triage changes the rows in memory first; these overrides stay laid over the core's rows until the core
   * has recorded the action, so a reload in between can't bring a Thread back.
   */
  const [overrides] = useState(() => new RowOverrides());
  /** Search: the query and its results; while it's open, the list shows the results instead of a Split. */
  const [search, setSearch] = useState<{ query: string; results: Array<ThreadRow>; server?: 'searching' | 'done' } | null>(null);
  const searchInput = useRef<HTMLInputElement>(null);
  /** Whether the search panel is down; the results stay in the list after it goes. */
  const [searchPanel, setSearchPanel] = useState(false);
  const searchRef = useRef(search);
  useLayoutEffect(() => {
    searchRef.current = search;
  });
  // Overrides (triage) lay over search results too; recomputed whenever the rows change.
  const rows = useMemo(() => (search ? overrides.apply(search.results) : filterOf(allRows)), [allRows, filterOf, search, overrides]);
  const summaries = useMemo(() => splitSummaries(splits, allRows), [splits, allRows]);
  // The menu bar shows the Inbox count, its unread count, or nothing, as Settings says.
  const prefs = usePrefs();
  const inbox = summaries.get('inbox');
  const menuCount = prefs.menuCount === 'off' ? 0 : prefs.menuCount === 'unread' ? (inbox?.unreadCount ?? 0) : (inbox?.count ?? 0);
  useEffect(() => window.normie.setInboxCount(menuCount), [menuCount]);
  const fromSnapshot = useRef(true);
  const [coreAnswered, setCoreAnswered] = useState(false);
  const painted = useRef(false);
  const [selected, setSelected] = useState(0);
  const [open, setOpen] = useState<{ key: string; subject: string; messages?: Array<ThreadMessage> } | null>(null);
  const openKeyRef = useRef<string | undefined>(undefined);
  useLayoutEffect(() => {
    openKeyRef.current = open?.key;
  });
  const selectedKey = useRef<string | undefined>(undefined);
  const reported = useRef(false);
  const [overlay, setOverlay] = useState(false);
  const [keyHelp, setKeyHelp] = useState(false);
  const [settings, setSettings] = useState<SettingsTab | null>(null);
  const theme = useTheme();
  const themeList = useThemes();
  const themeProblems = theme.problem ? [theme.problem, ...themeList.problems] : themeList.problems;
  useProblems('themes', themeProblems);
  /** The open palette: every action, or Labels for the selected Thread. */
  const [palette, setPalette] = useState<null | 'actions' | 'label'>(null);
  /** The time picker, and what it's for. */
  const [picker, setPicker] = useState<null | 'snooze'>(null);
  /** Drafts, fetched when the palette opens. */
  const [drafts, setDrafts] = useState<Array<DraftSummary>>([]);
  /** Messages scheduled with Send Later, fetched when the palette opens. */
  const [scheduled, setScheduled] = useState<Array<ScheduledSummary>>([]);
  const setNote = note;
  const checkSeq = useRef(0);
  const pickTheme = (id: string) => void chooseTheme({ theme: id, mode: theme.choice.mode }).then((t) => setNote(`Theme: ${t.themeName}`));
  const setColorMode = (mode: ColorMode) => void chooseTheme({ theme: theme.choice.theme, mode }).then(() => setNote(`Color Mode: ${COLOR_MODE_LABEL[mode]}`));
  /** Messages whose remote images the user loaded this session. */
  const [imagesAllowed, setImagesAllowed] = useState<ReadonlySet<number>>(new Set());
  const frame = useRef<FrameHandle | null>(null);
  /** The open composer and what it started with. */
  const [compose, setCompose] = useState<ComposeStart | null>(null);
  const composer = useRef<ComposerHandle | null>(null);
  const { snippets, problems: snippetProblems } = useSnippets();
  const lastSent = useRef<{ id: number; at: number; window: number } | null>(null);
  const labels = useLabels(core);
  const cache = useMemo(() => (core ? new ThreadCache(core) : null), [core]);
  /** Recent triage actions, newest last, for z. */
  const undoStack = useRef<Array<UndoEntry>>([]);
  const loadRows = useRef<() => void>(() => {});
  const filterRef = useRef<(r: Array<ThreadRow>) => Array<ThreadRow>>((r) => r);
  useLayoutEffect(() => {
    filterRef.current = filterOf;
  });

  // Rows for the visible Split live here, in renderer memory. Refreshed when the core says they changed.
  useEffect(() => {
    if (!core) {
      return;
    }
    let alive = true;
    const load = () =>
      core.rows('inbox').then((r) => {
        if (!alive) {
          return;
        }
        fromSnapshot.current = false;
        setCoreAnswered(true);
        r = overrides.apply(r);
        setAllRows(r);
        // Keep the selection on the same Thread when rows above it change.
        const shown = filterRef.current(r);
        const i = selectedKey.current ? shown.findIndex((x) => x.key === selectedKey.current) : -1;
        setSelected((s) => (i >= 0 ? i : Math.min(s, Math.max(0, shown.length - 1))));
      });
    loadRows.current = () => void load();
    void load();
    const off = core.onNotice((n) => {
      if (n.type === 'rows-changed' && n.split === 'inbox') {
        void load();
      }
    });
    return () => {
      alive = false;
      off();
    };
  }, [core, overrides]);

  // A body that arrives for the open Thread shows up without reopening it.
  useEffect(() => cache?.onLoaded((key, messages) => setOpen((o) => (o && o.key === key ? { ...o, messages } : o))), [cache]);

  // Keep the snapshot fresh for the next launch.
  useEffect(() => {
    if (fromSnapshot.current) {
      return;
    }
    const t = setTimeout(() => window.normie.saveSnapshot(allRows.slice(0, SNAPSHOT_ROWS)), 1000);
    return () => clearTimeout(t);
  }, [allRows]);

  useEffect(() => {
    selectedKey.current = rows[selected]?.key;
  }, [rows, selected]);

  const empty = !window.normie.fake && core !== null && accounts !== null && accounts.length === 0 && allRows.length === 0;

  // The first useful frame: snapshot rows, or whatever the core first answered. Main shows the window and starts sync.
  useEffect(() => {
    if (painted.current || (!allRows.length && !coreAnswered)) {
      return;
    }
    painted.current = true;
    const info = { rows: allRows.length, fromSnapshot: fromSnapshot.current };
    requestAnimationFrame(() => window.normie.firstPaint(info));
  }, [allRows, coreAnswered]);

  // Tell main the first useful screen is up (used by smoke runs and, later, the cold-start budget).
  useEffect(() => {
    if (reported.current || (!allRows.length && !empty)) {
      return;
    }
    reported.current = true;
    const info = { rows: allRows.length, view: allRows.length ? ('list' as const) : ('empty' as const), fromSnapshot: false };
    requestAnimationFrame(() => window.normie.ready(info));
  }, [allRows, empty]);

  const clamp = useCallback((i: number) => Math.max(0, Math.min(rows.length - 1, i)), [rows.length]);
  const rowsNow = useRef(rows);
  useLayoutEffect(() => {
    rowsNow.current = rows;
  });
  /** A row chosen with the pointer. */
  const selectKey = useCallback((key: string) => {
    const i = rowsNow.current.findIndex((r) => r.key === key);
    if (i >= 0) {
      setSelected(i);
    }
  }, []);
  const move = (to: (s: number) => number) => setSelected((s) => clamp(to(s)));

  /** Open the Thread at index i. Instant from the cache; otherwise resolves once its messages are shown. */
  const openAt = (i: number): Promise<void> | undefined => {
    const row = rows[clamp(i)];
    if (!row) {
      return undefined;
    }
    return openRow(row, clamp(i), rows);
  };

  function openRow(row: ThreadRow, i: number, list: Array<ThreadRow>): Promise<void> | undefined {
    if (!cache) {
      return undefined;
    }
    setSelected(i);
    if (row.unread) {
      const when = prefsNow().markRead;
      if (when === 'open') {
        markRead(row);
      } else if (when === 'delay') {
        // Read only if it's still open a moment later: skimming past doesn't count.
        setTimeout(() => openKeyRef.current === row.key && markRead(row), MARK_READ_DELAY_MS);
      }
    }
    cache.prefetch(list.slice(i + 1, i + 1 + PREFETCH).map((r) => r.key));
    const hit = cache.get(row.key);
    setOpen({ key: row.key, subject: row.subject, messages: hit });
    if (!hit) {
      return cache.load(row.key).then((messages) => setOpen((o) => (o?.key === row.key ? { ...o, messages } : o)));
    }
    return undefined;
  }

  // Keep the next Threads warm while moving through the list, too.
  useEffect(() => {
    if (rows.length && cache) {
      cache.prefetch(rows.slice(selected, selected + PREFETCH + 1).map((r) => r.key));
    }
  }, [cache, rows, selected]);

  /**
   * A triage action on the selected Thread: the row changes in this frame, then the core records it.
   * When the change removes the row, the selection stays put and lands on the next Thread (opened, in the reader).
   */
  const triage = (
    action: ThreadAction | ((r: ThreadRow) => ThreadAction),
    change: (r: ThreadRow) => ThreadRow | null,
    /** Run after reverting the server changes on undo, for state kept only locally (mute). */
    undoAfter?: ThreadAction,
  ) => {
    const i = clamp(selected);
    const row = rows[i];
    if (!row || !core) {
      return;
    }
    if (typeof action === 'function') {
      action = action(row);
    }
    overrides.setChange(row.key, change);
    const nextAll = overrides.apply(allRows);
    setAllRows(nextAll);
    const next = searchRef.current ? overrides.apply(searchRef.current.results) : filterOf(nextAll);
    const removed = next.length < rows.length;
    if (removed) {
      const after = prefsNow().afterTriage;
      const to = Math.max(0, Math.min(after === 'previous' ? i - 1 : i, next.length - 1));
      setSelected(to);
      selectedKey.current = next[to]?.key;
      if (open) {
        if (after !== 'list' && next[to]) {
          openRow(next[to], to, next)?.catch(logError);
        } else {
          setOpen(null);
        }
      }
    }
    const ids = core.act(row.key, action);
    const entry: UndoEntry = { key: row.key, prev: row, ids: ids.catch(() => []) };
    if (undoAfter) {
      entry.after = undoAfter;
    }
    undoStack.current.push(entry);
    if (undoStack.current.length > 50) {
      undoStack.current.shift();
    }
    // Drop the override once the core has the action, unless something newer (an undo) replaced it.
    const settle = (reload: boolean) => {
      overrides.dropChange(row.key, change);
      if (reload) {
        loadRows.current();
      }
    };
    // When nothing changed in the store, no notice will come: reload to drop the override.
    void ids.then(
      (x) => settle(!x.length),
      () => settle(true),
    );
  };

  /** Opening a Thread marks it read. Not an undoable action: u marks it unread again. */
  function markRead(row: ThreadRow) {
    if (!core) {
      return;
    }
    overrides.setChange(row.key, markedRead);
    setAllRows((rs) => rs.map((r) => (r.key === row.key ? markedRead(r) : r)));
    void core.act(row.key, { type: 'read', on: true }).finally(() => {
      overrides.dropChange(row.key, markedRead);
    });
  }

  /** Undo the last triage action: the row comes back as it was in this frame, then the core reverts it. */
  const undo = () => {
    const entry = undoStack.current.pop();
    if (!entry || !core) {
      return;
    }
    const restore = () => entry.prev;
    overrides.setChange(entry.key, restore);
    overrides.setInsert(entry.key, entry.prev);
    const nextAll = overrides.apply(allRows);
    setAllRows(nextAll);
    const next = searchRef.current ? overrides.apply(searchRef.current.results) : filterOf(nextAll);
    const i = next.findIndex((r) => r.key === entry.key);
    if (i >= 0) {
      setSelected(i);
      selectedKey.current = entry.key;
      const restored = next[i];
      if (open && restored) {
        openRow(restored, i, next)?.catch(logError);
      }
    }
    void entry.ids
      .then((ids) => core.undo(ids))
      .then(() => entry.after && core.act(entry.key, entry.after))
      .finally(() => {
        overrides.dropChange(entry.key, restore);
        overrides.dropInsert(entry.key, entry.prev);
        loadRows.current();
      });
  };

  const context = compose ? 'composer' : open ? 'reader' : 'list';

  const markers = useMemo(
    () =>
      accountOrder.length > 1 ? new Map(accountOrder.map((id, i) => [id, expected(ACCOUNT_COLORS[i % ACCOUNT_COLORS.length], 'an Account color')])) : undefined,
    [accountOrder],
  );
  /** Open a Split: the list starts at its top. */
  const openSplit = (id: string) => {
    if (!splits.some((s) => s.id === id)) {
      return;
    }
    setSplitId(id);
    setSelected(0);
    selectedKey.current = undefined;
    setOpen(null);
  };
  const stepSplit = (d: 1 | -1) => {
    const target = splits[(splits.indexOf(split) + d + splits.length) % splits.length];
    if (target) {
      openSplit(target.id);
    }
  };
  /** 1–9: one Account's Split (or, with one Account, the whole Inbox). 0: the whole Inbox. */
  const filterAccount = (n: number) => {
    if (n === 0 || accountOrder.length < 2) {
      return openSplit('inbox');
    }
    const id = accountOrder[n - 1];
    if (id) {
      openSplit(`account:${id}`);
    }
  };
  /** Add the selected Thread's sender to the VIP list, or take them off. */
  const setVip = (on: boolean) => {
    const sender = rows[clamp(selected)]?.tags?.sender;
    if (!sender || !core) {
      return;
    }
    void core.setVip(sender, on).then(() => setNote(on ? `${sender} is a VIP` : `${sender} is no longer a VIP`));
  };
  // Every action in the registry has a handler (Required makes the compiler say so), so the palette lists them all.
  const handlers: Required<Handlers> = {
    'list.down': () => move((s) => s + 1),
    'list.up': () => move((s) => s - 1),
    'list.top': () => move(() => 0),
    'list.bottom': () => move(() => rows.length - 1),
    'list.open': () => openAt(selected),
    'reader.next': () => openAt(selected + 1),
    'reader.prev': () => openAt(selected - 1),
    'reader.close': () => setOpen(null),
    'reader.pageDown': () => frame.current?.scrollPage(1),
    'reader.pageUp': () => frame.current?.scrollPage(-1),
    'reader.images': () => loadImages(false),
    'reader.imagesAlways': () => loadImages(true),
    'go.inbox': () => {
      setOpen(null);
      move(() => 0);
    },
    'mail.check': () => {
      const seq = ++checkSeq.current;
      setNote('Checking for new mail');
      void window.normie.checkMail().then((r) => {
        if (seq !== checkSeq.current) {
          return;
        }
        if (r.failed > 0 && r.newMail === 0) {
          setNote("Couldn't check for new mail");
        } else if (r.newMail > 0) {
          setNote(r.newMail === 1 ? '1 new message' : `${r.newMail} new messages`);
        } else {
          setNote('Up to date');
        }
      });
    },
    'thread.done': () => triage({ type: 'done' }, () => null),
    'thread.delete': () => triage({ type: 'delete' }, () => null),
    'thread.star': () =>
      triage(
        (r) => ({ type: 'star', on: !r.starred }),
        (r) => ({ ...r, starred: !r.starred }),
      ),
    'thread.mute': () => triage({ type: 'mute', on: true }, () => null, { type: 'mute', on: false }),
    'thread.unmute': () => triage({ type: 'mute', on: false }, (r) => r),
    'thread.toggleRead': () =>
      triage(
        (r) => ({ type: 'read', on: r.unread }),
        (r) => ({ ...r, unread: !r.unread }),
      ),
    undo,
    'dev.overlay': () => setOverlay((o) => !o),
    'palette.open': () => setPalette((p) => (p ? null : 'actions')),
    'help.keys': () => setKeyHelp(true),
    'filter.all': () => filterAccount(0),
    'split.next': () => stepSplit(1),
    'split.prev': () => stepSplit(-1),
    'update.check': () => {
      setNote('Checking for updates…');
      void window.normie.checkForUpdates().then((s) => setNote(updateNote(s)));
    },
    'update.install': () => {
      void window.normie.installUpdate().then((ok) => {
        if (!ok) {
          setNote('No update is ready to install. Check for Updates looks for one.');
        }
      });
    },
    'app.loginItem': () => {
      void window.normie
        .toggleLoginItem()
        .then((r) =>
          setNote(r.packaged ? `Start at login is ${r.on ? 'on' : 'off'}` : `Start at login is ${r.on ? 'on' : 'off'} (it applies to the installed app)`),
        );
    },
    'search.open': () => {
      setOpen(null);
      setSearch((s) => s ?? { query: '', results: [] });
      setSearchPanel(true);
      // Already down: back to its field. Otherwise the panel puts focus there as it opens.
      searchInput.current?.focus();
    },
    'search.close': () => closeSearch(),
    'settings.open': () => setSettings('accounts'),
    'theme.mode.system': () => setColorMode('system'),
    'theme.mode.light': () => setColorMode('light'),
    'theme.mode.dark': () => setColorMode('dark'),
    'thread.snooze': () => {
      if (rows[clamp(selected)]) {
        setPicker('snooze');
      }
    },
    'thread.unsnooze': () =>
      triage({ type: 'unsnooze' }, (r) => (r.tags ? { ...r, date: Date.now(), tags: { ...r.tags, snoozedUntil: undefined } } : { ...r, date: Date.now() })),
    'vip.add': () => setVip(true),
    'vip.remove': () => setVip(false),
    'filter.1': () => filterAccount(1),
    'filter.2': () => filterAccount(2),
    'filter.3': () => filterAccount(3),
    'filter.4': () => filterAccount(4),
    'filter.5': () => filterAccount(5),
    'filter.6': () => filterAccount(6),
    'filter.7': () => filterAccount(7),
    'filter.8': () => filterAccount(8),
    'filter.9': () => filterAccount(9),
    'compose.new': () => setCompose({ accountId: rows[clamp(selected)]?.accountId }),
    'send.undo': undoSend,
    'compose.reply': () => replyTo('reply'),
    'compose.replyAll': () => replyTo('replyAll'),
    'compose.forward': () => replyTo('forward'),
    'thread.label': () => {
      if (rows[clamp(selected)]) {
        setPalette('label');
      }
    },
  };
  const keymap = useKeymap();
  useProblems('splits.json', splitProblems);
  useProblems('snippets.json', snippetProblems);
  useProblems('keymap.json', keymap.problems);
  useKeys(context, handlers, keymap.actions);

  /** Run a registry action by id, as the palette and the native menus do. Of several ids, the one that applies here. */
  const latest = useRef({ handlers, context });
  // After every commit, before any menu or palette choice can run.
  useLayoutEffect(() => {
    latest.current = { handlers, context };
  });
  const runAction = useCallback((ids: Array<string>, fromMenu = false) => {
    const { handlers: h, context: ctx } = latest.current;
    // The Edit menu's Undo: typing in a field, or else Undo Send.
    const active = document.activeElement;
    const el = isHtmlElement(active) ? active : null;
    const typing = !!el && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName));
    if (ids[0] === 'edit.undo') {
      if (typing) {
        return void document.execCommand('undo');
      }
      return void h['send.undo']?.();
    }
    // From the menus while typing in a field, or with a form or the palette open: only Cmd commands run. (A plain key
    // can reach the menu as a key equivalent when the page answers slowly.) The palette's own choices always run.
    if (fromMenu && (typing || document.querySelector('.panel')) && !ids.some((x) => ACTIONS.find((a) => a.id === x)?.keys.some((k) => k.startsWith('Cmd-')))) {
      return;
    }
    const id = ids.find((x) => isActionId(x) && ACTIONS.some((a) => a.id === x && (a.contexts as ReadonlyArray<string>).includes(ctx)) && h[x]);
    if (id && isActionId(id)) {
      void h[id]?.();
    }
  }, []);
  useEffect(() => window.normie.onMenuAction((ids) => runAction(ids, true)), [runAction]);
  /** A row double-clicked: open it, as Enter does, once the selection is on it. */
  const openKey = useCallback(
    (key: string) => {
      flushSync(() => selectKey(key));
      runAction(['list.open']);
    },
    [selectKey, runAction],
  );
  const runner = useMemo((): ActionRunner => {
    const keys = new Map(keymap.actions.map((a) => [a.id, a.keys[0]]));
    return {
      run: (id) => runAction([id]),
      key: (id) => {
        const key = keys.get(id);
        return key ? keyLabel(key) : undefined;
      },
    };
  }, [keymap.actions, runAction]);

  // Settings can load remote images without asking: always, or when the open Thread's sender is someone you know.
  const openRowInfo = open ? (rows.find((r) => r.key === open.key) ?? allRows.find((r) => r.key === open.key)) : undefined;
  const autoImages = prefs.remoteImages === 'always' || (prefs.remoteImages === 'known' && !!(openRowInfo?.tags?.known || openRowInfo?.tags?.vip));
  const openMessages = open?.messages;
  const shownImages = useMemo(
    () => (autoImages && openMessages ? new Set([...imagesAllowed, ...openMessages.map((m) => m.id)]) : imagesAllowed),
    [autoImages, openMessages, imagesAllowed],
  );

  /** Show the open Thread's hidden images; `always` also remembers each sender. */
  function loadImages(always: boolean) {
    if (!open?.messages) {
      return;
    }
    const blocked = blockedMessages(open.messages, shownImages);
    if (!blocked.length) {
      return;
    }
    setImagesAllowed((s) => new Set([...s, ...blocked.map((m) => m.id)]));
    if (always && core) {
      const senders = new Set(blocked.flatMap((m) => (m.from ? [m.from.address.toLowerCase()] : [])));
      void Promise.all([...senders].map((a) => core.allowImagesFrom(a))).then(() => cache?.load(open.key, true));
    }
  }

  /** Open or save an attachment. Files that would run code are only ever saved. */
  const onAttachment = useCallback(
    (action: 'open' | 'save', messageId: number, index: number) => {
      if (!core) {
        return;
      }
      void core.attachment(messageId, index).then(async (file) => {
        if (!file) {
          return setNote('That attachment is no longer available.');
        }
        if (action === 'save') {
          return void (await window.normie.saveAttachment(file));
        }
        const r = await window.normie.openAttachment(file);
        if (r.reason === 'risky') {
          setNote(`"${file.filename}" could run code, so Normie won't open it. Save it to look at it.`);
        } else if (!r.ok) {
          setNote(`Couldn't open "${file.filename}": ${r.reason}`);
        }
      });
    },
    [core, setNote],
  );

  /** The Identities mail can go out from: one per Account for now (several come with milestone 4). */
  const identities: Array<Identity> = window.normie.fake
    ? [{ accountId: 'fake:me@example.com', from: { address: 'me@example.com' } }]
    : (accounts ?? [])
        .filter((a) => a.status === 'ok')
        .flatMap((a) => (a.identities?.length ? a.identities : [{ address: a.email }]).map((from) => ({ accountId: a.id, from })));

  const suggestContacts = useCallback((q: string) => (core ? core.contacts(q, 6) : Promise.resolve([])), [core]);

  const sendMessage = (m: OutgoingMessage, draftId?: number, sendAt?: number) => {
    if (!core) {
      return;
    }
    setCompose(null);
    if (sendAt !== undefined) {
      void core.send(m, draftId, sendAt).then(() => setNote(`Scheduled for ${describeWhen(new Date(sendAt), new Date(), hour12())}`));
      return;
    }
    const hold = prefsNow().undoSend * 1000;
    void core.send(m, draftId, undefined, hold).then((id) => {
      // A little less than the hold, for the round trip to the core.
      lastSent.current = hold ? { id, at: performance.now(), window: hold - 500 } : null;
      setNote(hold ? 'Sending… ⌘Z to undo' : 'Sending…');
    });
  };

  /** Reply, reply all or forward the latest message of the selected Thread. */
  function replyTo(kind: ReplyKind) {
    const row = rows[clamp(selected)];
    if (!row || !core || !cache) {
      return;
    }
    void cache.load(row.key).then(async (messages) => {
      const last = messages.at(-1);
      const original = last && (await core.original(last.id, kind === 'forward'));
      if (!original) {
        return setNote("Couldn't read that message.");
      }
      setCompose({
        accountId: row.accountId,
        ...planReply(
          kind,
          original,
          identities.map((i) => i.from),
        ),
      });
    });
  }

  /** Cmd-Z after sending: take the message back from the Outbox and reopen it. */
  function undoSend() {
    const sent = lastSent.current;
    if (!core || !sent || performance.now() - sent.at > sent.window) {
      return;
    }
    lastSent.current = null;
    void core.cancelSend(sent.id).then((m) => {
      if (m) {
        setCompose(m);
        setNote('Send undone');
      } else {
        setNote('Already sent');
      }
    });
  }

  // New mail in a notifying Split: a notification (unless Normie is in front), one per Thread per burst.
  const notified = useRef(new Map<string, number>());
  const splitsRef = useRef(splits);
  useLayoutEffect(() => {
    splitsRef.current = splits;
  });
  useEffect(
    () =>
      core?.onNotice((n) => {
        if (n.type !== 'arrived') {
          return;
        }
        void core.rows('inbox').then((r) => {
          const notices = toNotify(n.keys, r, splitsRef.current, notified.current, Date.now(), prefsNow().notify);
          if (document.hasFocus()) {
            return;
          }
          for (const note of notices) {
            window.normie.notify(note);
          }
        });
      }),
    [core],
  );

  // A clicked notification opens its Thread, in the whole Inbox.
  const openThreadRef = useRef<(key: string) => void>(() => {});
  useLayoutEffect(() => {
    openThreadRef.current = (key) => {
      const i = allRows.findIndex((r) => r.key === key);
      const row = allRows[i];
      if (!row) {
        return;
      }
      setSplitId('inbox');
      setCompose(null);
      openRow(row, i, allRows)?.catch(logError);
    };
  });
  useEffect(() => window.normie.onOpenThread((key) => openThreadRef.current(key)), []);

  // A message the server kept refusing comes back to the composer, with the reason.
  useEffect(
    () =>
      core?.onNotice((n) => {
        if (n.type !== 'send-failed') {
          return;
        }
        void core.cancelSend(n.id).then((m) => {
          if (m) {
            setCompose(m);
          }
          setNote(`Couldn't send: ${n.error}`);
        });
      }),
    [core, setNote],
  );

  /** Search the servers for mail that isn't stored here (older than what's synced, or in folders not synced). */
  const searchServer = (asked?: string) => {
    const query = asked ?? searchRef.current?.query ?? '';
    if (!core || !query.trim()) {
      return;
    }
    setSearch((s) => (s && s.query === query ? { ...s, server: 'searching' } : s));
    void core.searchServer(query).then((results) => {
      if (searchRef.current?.query !== query) {
        return;
      }
      setSearch({ query, results, server: 'done' });
    });
  };
  /** Run the search as the query changes (a short pause between keys first). */
  const searchTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const onSearchInput = (query: string) => {
    setSearch((s) => ({ query, results: s?.results ?? [] }));
    clearTimeout(searchTimer.current);
    searchTimer.current = setTimeout(() => {
      if (!core) {
        return;
      }
      void core.search(query).then((results) => {
        if (searchRef.current?.query !== query) {
          return;
        }
        setSearch({ query, results });
        setSelected(0);
        selectedKey.current = undefined;
        // Nothing here: ask the servers by themselves.
        if (!results.length && query.trim().length >= 2) {
          searchServer(query);
        }
      });
    }, 60);
  };
  function closeSearch() {
    clearTimeout(searchTimer.current);
    setSearchPanel(false);
    setSearch(null);
    setSelected(0);
    selectedKey.current = undefined;
  }

  /** Labels of the selected Thread's Account. */
  /** The selected Thread's Account's Labels, or folders to move to. */
  const rowLabels = (): LabelSet => labels.get(rows[clamp(selected)]?.accountId ?? '') ?? { moves: false, names: [] };
  // On a folder server a "Label" is a move, which takes the Thread out of the Inbox.
  const applyLabel = (label: string) => triage({ type: 'label', label, on: true }, rowLabels().moves ? () => null : (r) => r);
  const paletteItems = (mode: 'actions' | 'label'): Array<PaletteItem> => {
    const set = rowLabels();
    const labelItems = set.names.map((l) => ({ id: LABEL_ITEM + l, name: mode === 'label' ? l : `${set.moves ? 'Move to' : 'Label'}: ${l}`, keywords: l }));
    if (mode === 'label') {
      return labelItems;
    }
    // While writing: snippets, by name, with their trigger.
    if (compose) {
      return snippets.map((s) => ({
        id: SNIPPET_ITEM + s.trigger,
        name: `Snippet: ${s.name}`,
        hint: `;${s.trigger}`,
        keywords: `${s.trigger} ${s.text.slice(0, 60)}`,
      }));
    }
    const scheduledItems = scheduled.map((s) => ({
      id: SCHEDULED_ITEM + s.id,
      name: `Scheduled: ${s.subject || '(no subject)'}`,
      keywords: `scheduled later ${s.to}`,
      hint: describeWhen(new Date(s.sendAt), new Date(), hour12()),
    }));
    const draftItems = drafts.map((d) => {
      const item: PaletteItem = { id: DRAFT_ITEM + d.id, name: `Draft: ${d.subject || '(no subject)'}`, keywords: `draft ${d.to}` };
      if (d.to) {
        item.hint = d.to.slice(0, 30);
      }
      return item;
    });
    const themeItems = themeList.themes.map((t) => {
      const modes = `${t.light ? 'light ' : ''}${t.dark ? 'dark' : ''}`.trim();
      const item: PaletteItem = { id: THEME_ITEM + t.id, name: `Theme: ${t.name}`, keywords: `theme appearance colors ${modes}` };
      if (t.id === theme.themeId) {
        item.hint = 'current';
      }
      return item;
    });
    return [
      ...actionItems(keymap.actions, context, (id) => id !== 'palette.open'),
      ...themeItems,
      ...scheduledItems,
      ...draftItems,
      ...(rows.length ? labelItems : []),
    ];
  };

  useEffect(() => {
    if (palette === 'actions' && core) {
      void core.drafts().then(setDrafts);
      void core.scheduled().then(setScheduled);
    }
  }, [palette, core]);

  /** Take a scheduled message out of the Outbox and into the composer: edit it, send it now, schedule it again, or discard it. */
  function openScheduled(id: number) {
    void core?.cancelSend(id).then((m) => {
      if (!m) {
        return setNote('That message has already gone.');
      }
      setCompose(m);
      setNote('Out of the schedule: ⌘↩ sends now, ⌘⇧↩ schedules again, Discard cancels it');
    });
  }

  /** Reopen a draft where it was left. */
  function openDraft(id: number) {
    void core?.draft(id).then((d) => {
      if (!d) {
        return setNote('That draft is gone.');
      }
      const start: ComposeStart = { accountId: d.accountId, draftId: id, toText: d.to, ccText: d.cc, bccText: d.bcc, subject: d.subject, body: d.body };
      if (d.from) {
        start.from = d.from;
      }
      if (d.inReplyTo) {
        start.inReplyTo = d.inReplyTo;
      }
      if (d.references) {
        start.references = d.references;
      }
      if (d.attachments) {
        start.attachments = d.attachments;
      }
      setCompose(start);
    });
  }

  return (
    <main className="app">
      <Header
        splits={splits}
        openId={split.id}
        openCount={rows.length}
        summaries={summaries}
        onOpenSplit={openSplit}
        actions={keymap.actions}
        sync={
          <>
            <UpdateBadge onInstall={() => runAction(['update.install'])} />
            <SyncBadge core={core} />
          </>
        }
        onInbox={() => {
          closeSearch();
          openSplit('inbox');
        }}
        onSearch={() => runAction(['search.open'])}
        onCompose={() => runAction(['compose.new'])}
        onSettings={() => runAction(['settings.open'])}
        search={search ? <SearchChip search={searchState(search)} onEdit={() => runAction(['search.open'])} /> : null}
      />
      {search && searchPanel && (
        <SearchPanel
          search={searchState(search)}
          input={searchInput}
          onQuery={onSearchInput}
          onShow={() => {
            setSearchPanel(false);
            setSelected(0);
          }}
          onClose={closeSearch}
          onServer={() => searchServer()}
        />
      )}
      {empty ? (
        <EmptyState />
      ) : (
        <div className={open ? 'view reading' : 'view'}>
          <div className="lists" inert={!!open}>
            <ThreadList
              rows={rows}
              selected={selected}
              markers={markers}
              view={search ? 'search' : split.id}
              onSelect={selectKey}
              onOpen={openKey}
              actions={runner}
            />
            {!rows.length && (search ? !searchPanel && search.query.trim() !== '' : coreAnswered) && (
              <ListEmpty split={split.name} {...(search ? { search: { query: search.query.trim(), server: search.server } } : {})} />
            )}
          </div>
          {open && (
            <Reader
              threadKey={open.key}
              subject={open.subject}
              messages={open.messages}
              allowed={shownImages}
              frame={frame}
              onLoadImages={() => loadImages(false)}
              onAlwaysLoadImages={() => loadImages(true)}
              onAttachment={onAttachment}
              theme={theme.theme.id}
              back={search ? 'Search' : split.name}
              runner={runner}
            />
          )}
        </div>
      )}
      {compose && (
        <Panel title="Compose" className="compose-panel" initialFocus="none" dismissible={false} onClose={() => setCompose(null)}>
          <Suspense fallback={<section className="composer" />}>
            <Composer
              key={composeKey(compose)}
              start={compose}
              identities={identities}
              onSend={sendMessage}
              onClose={() => setCompose(null)}
              onSaveDraft={(id, content) => expected(core, 'the core').saveDraft(id, content)}
              suggest={suggestContacts}
              snippets={snippets}
              handle={composer}
              onDiscard={(id) => {
                if (id !== null) {
                  void core?.deleteDraft(id);
                }
                setNote('Draft discarded');
              }}
            />
          </Suspense>
        </Panel>
      )}
      {accounts && (
        <footer className="foot">
          <AccountBar accounts={accounts} />
        </footer>
      )}
      <Toasts />
      {overlay && <DevOverlay />}
      {settings && (
        <SettingsPanel
          accounts={accounts ?? []}
          theme={theme}
          themes={themeList.themes}
          onChooseTheme={(choice) => void chooseTheme(choice)}
          start={settings}
          onClose={() => setSettings(null)}
        />
      )}
      {keyHelp && <KeyHelp actions={keymap.actions} onClose={() => setKeyHelp(false)} />}
      {picker === 'snooze' && (
        <WhenPicker
          title="Snooze until"
          onClose={() => setPicker(null)}
          onPick={(until) => {
            setPicker(null);
            triage({ type: 'snooze', until }, (r) => ({ ...r, tags: { ...(r.tags ?? { newsletter: false, vip: false, known: false }), snoozedUntil: until } }));
          }}
        />
      )}
      {palette && (
        <Palette
          items={paletteItems(palette)}
          placeholder={palette === 'label' ? (rowLabels().moves ? 'Move to…' : 'Apply a Label') : compose ? 'Insert a snippet' : 'Type a command or Label'}
          onClose={() => setPalette(null)}
          onRun={(item) => {
            setPalette(null);
            if (item.id.startsWith(LABEL_ITEM)) {
              applyLabel(item.id.slice(LABEL_ITEM.length));
            } else if (item.id.startsWith(DRAFT_ITEM)) {
              openDraft(Number(item.id.slice(DRAFT_ITEM.length)));
            } else if (item.id.startsWith(THEME_ITEM)) {
              pickTheme(item.id.slice(THEME_ITEM.length));
            } else if (item.id.startsWith(SCHEDULED_ITEM)) {
              openScheduled(Number(item.id.slice(SCHEDULED_ITEM.length)));
            } else if (item.id.startsWith(SNIPPET_ITEM)) {
              composer.current?.insert(snippets.find((s) => s.trigger === item.id.slice(SNIPPET_ITEM.length))?.text ?? '');
            } else {
              runAction([item.id]);
            }
          }}
        />
      )}
    </main>
  );
}
