// Updates as a person sees them: a quiet Update mark in the header once one has downloaded, and a note when it does,
// when a download fails, or when a check they asked for comes back. Background checks that find nothing, or can't
// reach the feed (offline), stay silent.
import { useEffect, useRef, useState } from 'react';
import type { UpdateState } from '../core/types';
import { note } from './Toasts';

/**
 * What a check came to, as a note. A ready or failed update is announced both by the check that asked (its reply)
 * and by main's push, in no fixed order, so both say the same thing.
 */
export function updateNote(s: UpdateState): string {
  switch (s.type) {
    case 'current':
      return `Normie ${s.version} is the latest version`;
    case 'ready':
      return `${s.name} is ready: Restart to Update installs it`;
    case 'error':
      return `Couldn’t update Normie: ${s.message}`;
    case 'off':
      return s.reason === 'source'
        ? 'This build is from source: only builds from GitHub Releases update themselves'
        : 'Normie updates itself once it’s in the Applications folder';
    default:
      return 'Checking for updates…';
  }
}

export function UpdateBadge({ onInstall }: { onInstall: () => void }) {
  const [state, setState] = useState<UpdateState>({ type: 'idle' });
  const last = useRef<UpdateState['type']>('idle');

  useEffect(() => {
    void window.normie.updateState().then(setState);
    return window.normie.onUpdateState((s) => {
      // A download ends long after the check that started it, often a background one, so say how it went here.
      if ((s.type === 'ready' || s.type === 'error') && last.current === 'downloading') {
        note(updateNote(s));
      }
      last.current = s.type;
      setState(s);
    });
  }, []);

  return state.type === 'ready' ? (
    <button type="button" className="update-badge" title={`${state.name} is ready: click to restart and install it`} onClick={onInstall}>
      Update
    </button>
  ) : null;
}
