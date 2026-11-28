// The React Compiler memoizes the renderer's components and hooks (electron.vite.config.mts). Where it can't compile
// one it leaves that function as written and says nothing, so this keeps the list of what it skips from growing.
import { transformSync } from '@babel/core';
import { globSync, readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

/** Skipped on purpose: useVirtualizer changes its object in place, so ThreadList is memoized by hand. */
const SKIPPED = ['src/renderer/ThreadList.tsx: Use of incompatible library'];

interface CompilerEvent {
  kind: string;
  fnName?: string | null;
  reason?: string;
  detail?: { reason?: string; options?: { reason?: string } };
}

function compile(file: string) {
  const compiled: Array<string> = [];
  const skipped: Array<string> = [];
  const logEvent = (_: string | null, event: CompilerEvent) => {
    if (event.kind === 'CompileSuccess') {
      compiled.push(`${file} ${event.fnName ?? '(anonymous)'}`);
    } else if (event.kind === 'CompileError' || event.kind === 'CompileUnexpectedThrow' || event.kind === 'PipelineError') {
      // A skip names the file, not the function: the compiler's error doesn't carry it.
      skipped.push(`${file}: ${event.detail?.reason ?? event.detail?.options?.reason ?? event.reason ?? event.kind}`);
    }
  };
  transformSync(readFileSync(file, 'utf8'), {
    filename: file,
    babelrc: false,
    configFile: false,
    parserOpts: { plugins: ['typescript', 'jsx'] },
    plugins: [['babel-plugin-react-compiler', { logger: { logEvent } }]],
  });
  return { compiled, skipped };
}

describe('the React Compiler', () => {
  const results = globSync('src/renderer/**/*.{ts,tsx}')
    .sort()
    .map((file) => compile(file));

  it('compiles every component and hook but the ones it skips on purpose', () => {
    expect(results.flatMap((r) => r.skipped)).toEqual(SKIPPED);
  });

  it('compiles the app itself', () => {
    const compiled = results.flatMap((r) => r.compiled);
    expect(compiled).toContain('src/renderer/App.tsx Inbox');
    expect(compiled).toContain('src/renderer/MailFrame.tsx MailFrame');
  });
});
