// Themes: VS Code color theme files read as normie's colors.
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
  BUNDLED_THEME_GROUPS,
  choiceFrom,
  DEFAULT_CHOICE,
  groupThemes,
  legacyChoice,
  parseThemeFile,
  previewColors,
  resolveTheme,
  stripJsonc,
} from '../src/core/vscode-theme';
import type { ThemeFileSummary } from '../src/core/vscode-theme';
import { ThemeStore } from '../src/main/themes';
import { contrast, THEME_VARS, themeTokens } from '../src/renderer/theme-tokens';

const BUNDLED = path.join(import.meta.dirname, '../src/main/assets/themes');
const bundledIds = readdirSync(BUNDLED)
  .filter((n) => n.endsWith('.json'))
  .map((n) => n.slice(0, -5));

let dirs: Array<string> = [];
afterEach(() => {
  for (const d of dirs) {
    rmSync(d, { recursive: true, force: true });
  }
  dirs = [];
});
const tempDir = () => {
  const d = mkdtempSync(path.join(tmpdir(), 'normie-themes-'));
  dirs.push(d);
  return d;
};

const withBackground = (bg: string) => () => ({ text: `{"colors":{"editor.background":"${bg}"}}`, ref: 'x' });

describe('theme files', () => {
  it('reads JSON with comments and trailing commas, leaving strings alone', () => {
    const text = `{
      // a comment
      "name": "Has // and /* in it, too,",
      /* a block
         comment */
      "colors": { "editor.background": "#112233", }, // trailing
    }`;
    expect(JSON.parse(stripJsonc(text))).toEqual({ name: 'Has // and /* in it, too,', colors: { 'editor.background': '#112233' } });
  });

  it('keeps only real colors, and says what is wrong with a file that is not a color theme', () => {
    expect(parseThemeFile('{"colors":{"a":"#fff","b":null,"c":"red","d":"#12345"}}').colors).toEqual({ a: '#fff' });
    expect(() => parseThemeFile('{"colors": ')).toThrow(/isn't valid JSON/);
    expect(() => parseThemeFile('[]')).toThrow(/VS Code color theme/);
    expect(() => parseThemeFile('{"iconDefinitions":{}}')).toThrow(/has no "colors"/);
  });

  it('merges a theme over the themes it includes, and refuses a loop', () => {
    const files = new Map([
      ['top', '{"name":"Top","include":"./base.json","colors":{"editor.foreground":"#000000"}}'],
      ['./base.json', '{"type":"light","colors":{"editor.background":"#ffffff","editor.foreground":"#333333"}}'],
      ['loop', '{"include":"./loop2.json","colors":{}}'],
      ['./loop2.json', '{"include":"./loop2.json","colors":{}}'],
    ]);
    const read = (ref: string) => ({ text: files.get(ref) ?? '', ref });
    expect(resolveTheme('top', read)).toEqual({
      id: 'top',
      name: 'Top',
      type: 'light',
      colors: { 'editor.background': '#ffffff', 'editor.foreground': '#000000' },
    });
    expect(() => resolveTheme('loop', read)).toThrow(/includes itself/);
  });

  it('tells light from dark by the background when a theme does not say', () => {
    expect(resolveTheme('a', withBackground('#fdf6e3')).type).toBe('light');
    expect(resolveTheme('b', withBackground('#002b36')).type).toBe('dark');
  });
});

describe('theme colors as normie colors', () => {
  it.each(bundledIds)('%s sets every color, with readable text', (id) => {
    const t = new ThemeStore(BUNDLED, tempDir()).resolve(id);
    const tokens = themeTokens(t.colors, t.type);
    expect(Object.keys(tokens).toSorted()).toEqual([...THEME_VARS].toSorted());
    for (const v of Object.values(tokens)) {
      expect(v).toMatch(/^#[0-9a-f]{6,8}$/i);
    }
    expect(contrast(tokens['--fg'], tokens['--ground'])).toBeGreaterThanOrEqual(4.5);
    expect(contrast(tokens['--fg2'], tokens['--ground'])).toBeGreaterThanOrEqual(4.5);
    expect(contrast(tokens['--fg3'], tokens['--ground'])).toBeGreaterThanOrEqual(3);
    expect(contrast(tokens['--fg'], tokens['--sel'])).toBeGreaterThanOrEqual(4.5);
    expect(contrast(tokens['--accent'], tokens['--ground'])).toBeGreaterThanOrEqual(3);
  });

  it('takes Normie Dark as written', () => {
    const t = new ThemeStore(BUNDLED, tempDir()).resolve('normie-dark');
    const tokens = themeTokens(t.colors, t.type);
    expect(tokens['--ground']).toBe('#1a1725');
    expect(tokens['--accent']).toBe('#b49bff');
    expect(tokens['--ansi-yellow']).toBe('#ffd166');
  });

  it('fills what a sparse theme leaves out from its background and foreground', () => {
    const tokens = themeTokens({ 'editor.background': '#ffffff', 'editor.foreground': '#222222' }, 'light');
    expect(tokens['--ground']).toBe('#ffffff');
    expect(tokens['--line']).not.toBe('#ffffff');
    // VS Code's own terminal colors stand in for the Split colors.
    expect(tokens['--ansi-blue']).toBe('#0451a5');
  });

  it('skips a selection meant for white text, and a border that is fully transparent', () => {
    const tokens = themeTokens(
      { 'editor.background': '#ffffff', 'editor.foreground': '#000000', 'list.activeSelectionBackground': '#0060c0', 'editorGroup.border': '#00000000' },
      'light',
    );
    expect(tokens['--sel']).not.toBe('#0060c0');
    expect(tokens['--line']).not.toBe('#000000');
  });

  it('moves text a theme makes too faint toward its foreground', () => {
    const tokens = themeTokens({ 'editor.background': '#ffffff', 'editor.foreground': '#000000', descriptionForeground: '#eeeeee' }, 'light');
    expect(contrast(tokens['--fg2'], '#ffffff')).toBeGreaterThanOrEqual(4.5);
  });
});

describe('the themes folders', () => {
  it('groups bundled pairs, auto-pairs user -light/-dark files, keeps single-mode files standalone, and reports broken files', () => {
    const user = tempDir();
    writeFileSync(path.join(user, 'mine.json'), '{"name":"Mine","type":"dark","colors":{"editor.background":"#101010"}}');
    writeFileSync(path.join(user, 'custom-light.json'), '{"name":"Custom Light","type":"light","colors":{"editor.background":"#fafafa"}}');
    writeFileSync(path.join(user, 'custom-dark.json'), '{"name":"Custom Dark","type":"dark","colors":{"editor.background":"#111111"}}');
    writeFileSync(path.join(user, 'nord.json'), '{"name":"My Nord","colors":{"editor.background":"#2e3440"}}');
    writeFileSync(path.join(user, 'kanagawa-wave.json'), '{"name":"My Kanagawa Wave","type":"dark","colors":{"editor.background":"#1f1f28"}}');
    writeFileSync(path.join(user, 'broken.json'), '{"colors":');
    const { themes, problems } = new ThemeStore(BUNDLED, user).list();

    for (const g of BUNDLED_THEME_GROUPS) {
      expect(
        themes.find((t) => t.id === g.id),
        g.id,
      ).toMatchObject({
        id: g.id,
        name: g.name,
        light: { id: g.light, type: 'light' },
        dark: { id: g.dark, type: 'dark' },
      });
    }
    expect(themes.find((t) => t.id === 'dracula')).toMatchObject({
      id: 'dracula',
      name: 'Dracula',
      source: 'bundled',
      dark: { id: 'dracula', type: 'dark' },
    });
    expect(themes.find((t) => t.id === 'catppuccin-frappe')).toMatchObject({
      id: 'catppuccin-frappe',
      source: 'bundled',
      dark: { id: 'catppuccin-frappe', type: 'dark' },
    });
    expect(themes.find((t) => t.id === 'catppuccin-macchiato')).toMatchObject({
      id: 'catppuccin-macchiato',
      source: 'bundled',
      dark: { id: 'catppuccin-macchiato', type: 'dark' },
    });
    expect(themes.find((t) => t.id === 'mine')).toEqual({
      id: 'mine',
      name: 'Mine',
      source: 'user',
      dark: { id: 'mine', type: 'dark', source: 'user', colors: { 'editor.background': '#101010' } },
    });
    expect(themes.find((t) => t.id === 'custom')).toMatchObject({
      id: 'custom',
      name: 'Custom',
      source: 'user',
      light: { id: 'custom-light', type: 'light', source: 'user' },
      dark: { id: 'custom-dark', type: 'dark', source: 'user' },
    });
    expect(themes.find((t) => t.id === 'nord')).toMatchObject({ name: 'My Nord', source: 'user', dark: { id: 'nord', source: 'user' } });
    expect(themes.find((t) => t.id === 'kanagawa')).toMatchObject({
      name: 'Kanagawa',
      source: 'user',
      light: { id: 'kanagawa-lotus', source: 'bundled' },
      dark: { id: 'kanagawa-wave', source: 'user' },
    });
    expect(themes.find((t) => t.id === 'normie')).toMatchObject({
      name: 'Normie',
      source: 'bundled',
      light: { id: 'normie-light', type: 'light', source: 'bundled' },
      dark: { id: 'normie-dark', type: 'dark', source: 'bundled' },
    });
    expect(problems).toEqual([expect.stringMatching(/^themes\/broken\.json isn't valid JSON/)]);
  });

  it('does not auto-pair user -light/-dark files when the base id collides with a bundled Theme', () => {
    const files: Array<ThemeFileSummary> = [
      { id: 'normie-light', name: 'Normie Light', type: 'light', source: 'bundled', colors: {} },
      { id: 'normie-dark', name: 'Normie Dark', type: 'dark', source: 'bundled', colors: {} },
      { id: 'normie-extra-light', name: 'Extra Light', type: 'light', source: 'user', colors: {} },
      { id: 'normie-extra-dark', name: 'Extra Dark', type: 'dark', source: 'user', colors: {} },
    ];
    const grouped = groupThemes(files);
    expect(grouped.find((t) => t.id === 'normie-extra')).toMatchObject({
      name: 'Extra',
      light: { id: 'normie-extra-light' },
      dark: { id: 'normie-extra-dark' },
    });
  });

  it('lists each theme variant with just the colors its tile needs, which paint it the same as the whole file', () => {
    const store = new ThemeStore(BUNDLED, tempDir());
    for (const t of store.list().themes) {
      for (const v of [t.light, t.dark].filter((x) => x !== undefined)) {
        const full = store.resolve(v.id);
        expect(Object.keys(v.colors).length, v.id).toBeLessThan(Object.keys(full.colors).length);
        expect(themeTokens(v.colors, v.type), v.id).toEqual(themeTokens(full.colors, full.type));
      }
    }
    expect(previewColors({ 'editor.background': '#fff', 'tab.border': '#000', 'terminal.ansiRed': '#f00' })).toEqual({
      'editor.background': '#fff',
      'terminal.ansiRed': '#f00',
    });
  });

  it('never includes a file outside the theme folders', () => {
    const user = tempDir();
    const outside = tempDir();
    writeFileSync(path.join(outside, 'secret.json'), '{"colors":{}}');
    mkdirSync(path.join(user, 'sub'));
    writeFileSync(path.join(user, 'sneaky.json'), `{"include":"../${path.basename(outside)}/secret.json","colors":{}}`);
    expect(() => new ThemeStore(BUNDLED, user).resolve('sneaky')).toThrow(/isn't there/);
  });

  it('picks light or dark for dual-mode Themes, keeps single-mode Themes in their own mode, and falls back when missing', () => {
    const store = new ThemeStore(BUNDLED, tempDir());
    expect(store.active({ theme: 'kanagawa', mode: 'system' }, false).theme.id).toBe('kanagawa-lotus');
    expect(store.active({ theme: 'kanagawa', mode: 'system' }, true).theme.id).toBe('kanagawa-wave');
    expect(store.active({ theme: 'kanagawa', mode: 'light' }, true).theme.id).toBe('kanagawa-lotus');
    expect(store.active({ theme: 'kanagawa', mode: 'dark' }, false).theme.id).toBe('kanagawa-wave');

    // A single-mode Theme renders in its available mode without error even when the opposite Color Mode is selected.
    const dracula = store.active({ theme: 'dracula', mode: 'light' }, false);
    expect(dracula.theme.id).toBe('dracula');
    expect(dracula.theme.type).toBe('dark');
    expect(dracula.problem).toBeUndefined();

    const { theme, themeId, problem } = store.active({ theme: 'deleted', mode: 'system' }, true);
    expect(theme.id).toBe('normie-dark');
    expect(themeId).toBe('normie');
    expect(problem).toMatch(/deleted/);
    expect(store.active(DEFAULT_CHOICE, false).theme.id).toBe('normie-light');
  });

  it('ships a notice for every bundled theme it did not write', () => {
    const notice = readFileSync(path.join(BUNDLED, 'NOTICE.md'), 'utf8');
    for (const id of bundledIds.filter((i) => !i.startsWith('normie-'))) {
      expect(notice).toContain(`${id}.json`);
    }
  });
});

describe('the choice', () => {
  it('reads the grouped format and migrates earlier settings.json formats', () => {
    expect(choiceFrom({ theme: 'kanagawa', mode: 'dark' })).toEqual({ theme: 'kanagawa', mode: 'dark' });
    expect(choiceFrom({ theme: 'kanagawa', mode: 'bogus' })).toEqual({ theme: 'kanagawa', mode: 'system' });
    expect(choiceFrom({ mode: 'fixed', id: 'nord' })).toEqual({ theme: 'nord', mode: 'system' });
    expect(choiceFrom({ mode: 'fixed', id: 'catppuccin-mocha' })).toEqual({ theme: 'catppuccin', mode: 'dark' });
    expect(choiceFrom({ mode: 'fixed', id: 'solarized-light' })).toEqual({ theme: 'solarized', mode: 'light' });
    expect(choiceFrom({ mode: 'system', dark: 'dracula' })).toEqual({ theme: 'dracula', mode: 'system' });
    expect(choiceFrom({ mode: 'system', light: 'solarized-light', dark: 'normie-dark' })).toEqual({ theme: 'solarized', mode: 'system' });
    expect(choiceFrom({ mode: 'system', light: 'catppuccin-latte', dark: 'catppuccin-mocha' })).toEqual({ theme: 'catppuccin', mode: 'system' });
    expect(choiceFrom('nonsense')).toEqual(DEFAULT_CHOICE);
    expect(legacyChoice('mocha')).toEqual({ theme: 'catppuccin', mode: 'dark' });
    expect(legacyChoice('latte')).toEqual({ theme: 'catppuccin', mode: 'light' });
    expect(legacyChoice('system')).toEqual({ theme: 'catppuccin', mode: 'system' });
    expect(legacyChoice(null)).toBeUndefined();
  });
});
