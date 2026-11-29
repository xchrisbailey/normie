// The one registry of actions. The key handler, and later the palette and native menus, are views over it.
import type { ActionDef } from './keys';

export const ACTIONS = [
  { id: 'list.down', name: 'Next Thread', keys: ['j', 'ArrowDown'], contexts: ['list'] },
  { id: 'list.up', name: 'Previous Thread', keys: ['k', 'ArrowUp'], contexts: ['list'] },
  { id: 'list.top', name: 'First Thread', keys: ['g g'], contexts: ['list'] },
  { id: 'list.bottom', name: 'Last Thread', keys: ['Shift-G'], contexts: ['list'] },
  { id: 'list.open', name: 'Open Thread', keys: ['Enter', 'o'], contexts: ['list'] },
  { id: 'reader.next', name: 'Next Thread', keys: ['j', 'ArrowDown'], contexts: ['reader'] },
  { id: 'reader.prev', name: 'Previous Thread', keys: ['k', 'ArrowUp'], contexts: ['reader'] },
  { id: 'reader.pageDown', name: 'Scroll Down', keys: ['Space'], contexts: ['reader'] },
  { id: 'reader.pageUp', name: 'Scroll Up', keys: ['Shift-Space'], contexts: ['reader'] },
  { id: 'reader.images', name: 'Load Images', keys: ['i'], contexts: ['reader'] },
  { id: 'reader.imagesAlways', name: 'Always Load Images from Sender', keys: ['Shift-I'], contexts: ['reader'] },
  { id: 'reader.close', name: 'Back to List', keys: ['Escape'], contexts: ['reader'] },
  { id: 'compose.new', name: 'Compose', keys: ['c'], contexts: ['list', 'reader'] },
  { id: 'compose.reply', name: 'Reply', keys: ['r'], contexts: ['list', 'reader'] },
  { id: 'compose.replyAll', name: 'Reply All', keys: ['Shift-R'], contexts: ['list', 'reader'] },
  { id: 'compose.forward', name: 'Forward', keys: ['f'], contexts: ['list', 'reader'] },
  { id: 'send.undo', name: 'Undo Send', keys: ['Cmd-Z'], contexts: ['list', 'reader'] },
  { id: 'search.open', name: 'Search', keys: ['/'], contexts: ['list', 'reader'] },
  { id: 'search.close', name: 'Close Search', keys: ['Escape'], contexts: ['list'] },
  { id: 'thread.done', name: 'Mark Done', keys: ['e'], contexts: ['list', 'reader'] },
  { id: 'thread.star', name: 'Star or Unstar', keys: ['s'], contexts: ['list', 'reader'] },
  { id: 'thread.delete', name: 'Delete', keys: ['#'], contexts: ['list', 'reader'] },
  { id: 'thread.toggleRead', name: 'Mark Read or Unread', keys: ['u'], contexts: ['list', 'reader'] },
  { id: 'thread.label', name: 'Apply Label', keys: ['l'], contexts: ['list', 'reader'] },
  { id: 'thread.snooze', name: 'Snooze', keys: ['h'], contexts: ['list', 'reader'] },
  { id: 'thread.unsnooze', name: 'Unsnooze', keys: ['Shift-U'], contexts: ['list', 'reader'] },
  { id: 'thread.mute', name: 'Mute', keys: ['m'], contexts: ['list', 'reader'] },
  { id: 'thread.unmute', name: 'Unmute', keys: [], contexts: ['list', 'reader'] },
  { id: 'undo', name: 'Undo', keys: ['z'], contexts: ['list', 'reader'] },
  { id: 'split.next', name: 'Next Split', keys: ['Tab'], contexts: ['list', 'reader'] },
  { id: 'split.prev', name: 'Previous Split', keys: ['Shift-Tab'], contexts: ['list', 'reader'] },
  { id: 'vip.add', name: 'Add Sender to VIP', keys: [], contexts: ['list', 'reader'] },
  { id: 'vip.remove', name: 'Remove Sender from VIP', keys: [], contexts: ['list', 'reader'] },
  { id: 'filter.all', name: 'Show All Accounts', keys: ['0'], contexts: ['list', 'reader'] },
  { id: 'filter.1', name: 'Show Account 1', keys: ['1'], contexts: ['list', 'reader'] },
  { id: 'filter.2', name: 'Show Account 2', keys: ['2'], contexts: ['list', 'reader'] },
  { id: 'filter.3', name: 'Show Account 3', keys: ['3'], contexts: ['list', 'reader'] },
  { id: 'filter.4', name: 'Show Account 4', keys: ['4'], contexts: ['list', 'reader'] },
  { id: 'filter.5', name: 'Show Account 5', keys: ['5'], contexts: ['list', 'reader'] },
  { id: 'filter.6', name: 'Show Account 6', keys: ['6'], contexts: ['list', 'reader'] },
  { id: 'filter.7', name: 'Show Account 7', keys: ['7'], contexts: ['list', 'reader'] },
  { id: 'filter.8', name: 'Show Account 8', keys: ['8'], contexts: ['list', 'reader'] },
  { id: 'filter.9', name: 'Show Account 9', keys: ['9'], contexts: ['list', 'reader'] },
  { id: 'go.inbox', name: 'Go to Inbox', keys: ['g i'], contexts: ['list', 'reader'] },
  { id: 'mail.check', name: 'Check for New Mail', keys: ['Cmd-Shift-N'], contexts: ['list', 'reader'] },
  { id: 'help.keys', name: 'Show Keyboard Shortcuts', keys: ['?'], contexts: ['list', 'reader'] },
  { id: 'palette.open', name: 'Command Palette', keys: ['Cmd-K'], contexts: ['list', 'reader', 'composer'] },
  { id: 'settings.open', name: 'Settings', keys: ['Cmd-,'], contexts: ['list', 'reader'] },
  { id: 'theme.system', name: 'Theme: Follow the System', keys: [], contexts: ['list', 'reader'] },
  { id: 'app.loginItem', name: 'Start at Login: On or Off', keys: [], contexts: ['list', 'reader'] },
  { id: 'dev.overlay', name: 'Toggle Performance Overlay', keys: ['Cmd-Shift-D'], contexts: ['list', 'reader', 'composer'] },
] as const satisfies ReadonlyArray<ActionDef>;

export type ActionId = (typeof ACTIONS)[number]['id'];

const ACTION_IDS: ReadonlySet<string> = new Set(ACTIONS.map((a) => a.id));

/** Whether an id from a key resolution or a menu is one of the registry's actions. */
export const isActionId = (id: string): id is ActionId => ACTION_IDS.has(id);
