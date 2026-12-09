// VS Code color themes as normie's themes. A theme file is read as VS Code writes it: JSON with comments and
// trailing commas, an optional `include` of a base theme, and a `colors` map. Only `colors` is used; the token colors
// are for code. Pure: main hands in a way to read a file by name.
import { errorMessage } from './errors';
import { isJsonObject, parseJson } from './json';

export type ThemeType = 'light' | 'dark';

export interface ThemeFile {
  name?: string;
  type?: ThemeType;
  include?: string;
  colors: Record<string, string>;
}

/** A theme ready to apply: its colors merged over every theme it includes. */
export interface ResolvedTheme {
  id: string;
  name: string;
  type: ThemeType;
  colors: Record<string, string>;
}

/** JSONC to JSON: drops // and block comments, then trailing commas, leaving strings alone. */
export function stripJsonc(text: string): string {
  const noComments = walk(text, (c, i) => {
    if (c !== '/' || (text[i + 1] !== '/' && text[i + 1] !== '*')) {
      return -1;
    }
    const end = text[i + 1] === '/' ? text.indexOf('\n', i) : text.indexOf('*/', i + 2);
    return end < 0 ? text.length : text[i + 1] === '/' ? end : end + 2;
  });
  return walk(noComments, (c, i) => {
    if (c !== ',') {
      return -1;
    }
    let j = i + 1;
    while (j < noComments.length && /\s/.test(noComments.charAt(j))) {
      j++;
    }
    return noComments[j] === '}' || noComments[j] === ']' ? i + 1 : -1;
  });
}

/**
 * Copy `text`, skipping what `skip` asks to: given a character outside a string, it returns the index past it where
 * copying resumes, or -1 to keep the character.
 */
function walk(text: string, skip: (c: string, i: number) => number): string {
  let out = '';
  let i = 0;
  while (i < text.length) {
    const c = text.charAt(i);
    if (c === '"') {
      let j = i + 1;
      while (j < text.length && text[j] !== '"') {
        j += text[j] === '\\' ? 2 : 1;
      }
      out += text.slice(i, j + 1);
      i = j + 1;
      continue;
    }
    const resume = skip(c, i);
    if (resume === -1) {
      out += c;
      i++;
    } else {
      i = resume;
    }
  }
  return out;
}

/** VS Code's `type` values (and the older `uiTheme` ones) as light or dark. */
export function themeTypeOf(value: unknown): ThemeType | undefined {
  if (value === 'light' || value === 'hc-light' || value === 'vs') {
    return 'light';
  }
  if (value === 'dark' || value === 'hc-dark' || value === 'hc-black' || value === 'vs-dark') {
    return 'dark';
  }
  return undefined;
}

/** Parse a theme file's text. Throws with a reason a person can act on. */
export function parseThemeFile(text: string): ThemeFile {
  let v;
  try {
    v = parseJson(stripJsonc(text));
  } catch (error) {
    throw new Error(`isn't valid JSON: ${errorMessage(error)}`, { cause: error });
  }
  if (!isJsonObject(v)) {
    throw new Error('should be a VS Code color theme: an object with "colors"');
  }
  const colors: Record<string, string> = {};
  const raw = v.colors;
  if (raw !== undefined && !isJsonObject(raw)) {
    throw new Error('"colors" should be an object of color names to colors');
  }
  for (const [k, c] of Object.entries(raw ?? {})) {
    // null is VS Code's way to say "use the default": leaving the key out does the same here.
    if (typeof c === 'string' && isColor(c)) {
      colors[k] = c;
    }
  }
  const file: ThemeFile = { colors };
  if (typeof v.name === 'string' && v.name.trim()) {
    file.name = v.name.trim();
  } else if (typeof v.displayName === 'string' && v.displayName.trim()) {
    file.name = v.displayName.trim();
  }
  const type = themeTypeOf(v.type);
  if (type) {
    file.type = type;
  }
  if (typeof v.include === 'string' && v.include.trim()) {
    file.include = v.include.trim();
  }
  if (raw === undefined && !file.include) {
    throw new Error('has no "colors" (only color themes work, not icon or product themes)');
  }
  return file;
}

/** A color VS Code accepts in a theme: #rgb, #rgba, #rrggbb or #rrggbbaa. */
export const isColor = (c: string) => /^#(?:[0-9a-f]{3,4}|[0-9a-f]{6}|[0-9a-f]{8})$/i.test(c);

const lin = (x: number) => {
  const s = x / 255;
  return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
};

/** Relative luminance of a #hex color, ignoring alpha. */
export function luminance(hex: string): number {
  const [r, g, b] = rgbOf(hex);
  return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
}

/** A #hex color's red, green, blue (0–255) and alpha (0–1). */
export function rgbOf(hex: string): [number, number, number, number] {
  let h = hex.slice(1);
  if (h.length <= 4) {
    h = h
      .split('')
      .map((x) => x + x)
      .join('');
  }
  const n = (i: number) => Number.parseInt(h.slice(i, i + 2), 16);
  return [n(0), n(2), n(4), h.length === 8 ? n(6) / 255 : 1];
}

/**
 * Read a theme and every theme it includes, base first, so the theme's own colors win. `read` gets a theme's file
 * by the path in `include` relative to the including file, or by id for the top one.
 */
export function resolveTheme(id: string, read: (ref: string, from?: string) => { text: string; ref: string }): ResolvedTheme {
  const chain: Array<ThemeFile> = [];
  const seen = new Set<string>();
  let ref: string | undefined = id;
  let from: string | undefined;
  while (ref !== undefined) {
    if (chain.length >= 8) {
      throw new Error('includes too many themes (8 at most)');
    }
    const got = read(ref, from);
    if (seen.has(got.ref)) {
      throw new Error(`includes itself (${ref})`);
    }
    seen.add(got.ref);
    let file;
    try {
      file = parseThemeFile(got.text);
    } catch (error) {
      throw new Error(chain.length ? `its base theme ${ref} ${errorMessage(error)}` : errorMessage(error), { cause: error });
    }
    chain.push(file);
    from = got.ref;
    ref = file.include;
  }
  const top = chain[0];
  const colors: Record<string, string> = {};
  for (const f of chain.toReversed()) {
    Object.assign(colors, f.colors);
  }
  const bg = colors['editor.background'];
  const type = chain.map((f) => f.type).find((t) => t !== undefined) ?? (bg && luminance(bg) > 0.4 ? 'light' : 'dark');
  return { id, name: top?.name ?? id, type, colors };
}

/** A single light or dark file inside a grouped Theme. */
export interface ThemeVariant {
  id: string;
  type: ThemeType;
  source: 'bundled' | 'user';
  /** The colors normie reads from the theme (see previewColors), for its tile in Settings. */
  colors: Record<string, string>;
}

/** One resolved theme file reduced to what grouping and previews need. */
export interface ThemeFileSummary extends ThemeVariant {
  name: string;
}

/** What the renderer needs to list a grouped Theme without loading every full file. */
export interface ThemeSummary {
  id: string;
  name: string;
  /** Bundled with the app, or from (or overridden by) the user's themes folder. */
  source: 'bundled' | 'user';
  light?: ThemeVariant;
  dark?: ThemeVariant;
}

export interface BundledThemeGroup {
  id: string;
  name: string;
  light: string;
  dark: string;
}

export const BUNDLED_THEME_GROUPS: ReadonlyArray<BundledThemeGroup> = [
  { id: 'normie', name: 'Normie', light: 'normie-light', dark: 'normie-dark' },
  { id: 'catppuccin', name: 'Catppuccin', light: 'catppuccin-latte', dark: 'catppuccin-mocha' },
  { id: 'github', name: 'GitHub', light: 'github-light-default', dark: 'github-dark-default' },
  { id: 'gruvbox', name: 'Gruvbox', light: 'gruvbox-light-medium', dark: 'gruvbox-dark-medium' },
  { id: 'kanagawa', name: 'Kanagawa', light: 'kanagawa-lotus', dark: 'kanagawa-wave' },
  { id: 'rose-pine', name: 'Rosé Pine', light: 'rose-pine-dawn', dark: 'rose-pine' },
  { id: 'solarized', name: 'Solarized', light: 'solarized-light', dark: 'solarized-dark' },
  { id: 'tokyo-night', name: 'Tokyo Night', light: 'tokyo-night-light', dark: 'tokyo-night' },
];

const toVariant = (f: ThemeFileSummary): ThemeVariant => ({ id: f.id, type: f.type, source: f.source, colors: f.colors });

const stripModeSuffix = (name: string) => name.replace(/\s+(?:light|dark)$/i, '').trim();

/**
 * Group loaded theme files into user-facing Themes: bundled light/dark pairs first, then `<base>-light` / `<base>-dark`
 * pairs, then standalone single-mode files, sorted by name.
 */
export function groupThemes(files: ReadonlyArray<ThemeFileSummary>): Array<ThemeSummary> {
  const byId = new Map(files.map((f) => [f.id, f]));
  const used = new Set<string>();
  const emittedIds = new Set<string>();
  const themes: Array<ThemeSummary> = [];

  for (const g of BUNDLED_THEME_GROUPS) {
    const light = byId.get(g.light);
    const dark = byId.get(g.dark);
    if (!light && !dark) {
      continue;
    }
    if (light) {
      used.add(light.id);
    }
    if (dark) {
      used.add(dark.id);
    }
    emittedIds.add(g.id);
    const summary: ThemeSummary = {
      id: g.id,
      name: g.name,
      source: light?.source === 'user' || dark?.source === 'user' ? 'user' : 'bundled',
    };
    if (light) {
      summary.light = toVariant(light);
    }
    if (dark) {
      summary.dark = toVariant(dark);
    }
    themes.push(summary);
  }

  for (const f of files) {
    if (used.has(f.id) || !f.id.endsWith('-light') || f.type !== 'light') {
      continue;
    }
    const base = f.id.slice(0, -'-light'.length);
    const dark = byId.get(`${base}-dark`);
    if (!base || emittedIds.has(base) || !dark || used.has(dark.id) || dark.type !== 'dark') {
      continue;
    }
    used.add(f.id);
    used.add(dark.id);
    emittedIds.add(base);
    themes.push({
      id: base,
      name: stripModeSuffix(f.name) || stripModeSuffix(dark.name) || base,
      source: f.source === 'user' || dark.source === 'user' ? 'user' : 'bundled',
      light: toVariant(f),
      dark: toVariant(dark),
    });
  }

  for (const f of files) {
    if (used.has(f.id)) {
      continue;
    }
    themes.push({
      id: f.id,
      name: f.name,
      source: f.source,
      [f.type]: toVariant(f),
    });
  }

  themes.sort((a, b) => a.name.localeCompare(b.name));
  return themes;
}

/** Every VS Code key normie's CSS variables come from (theme-tokens reads only these). */
const TOKEN_KEYS = new Set([
  'editor.background',
  'editor.foreground',
  'foreground',
  'list.inactiveSelectionBackground',
  'list.activeSelectionBackground',
  'list.hoverBackground',
  'editorWidget.background',
  'editorWidget.border',
  'sideBar.background',
  'sideBar.border',
  'editorGroup.border',
  'panel.border',
  'input.border',
  'dropdown.border',
  'descriptionForeground',
  'editorLineNumber.foreground',
  'disabledForeground',
  'focusBorder',
  'button.background',
  'button.foreground',
  'textLink.foreground',
  'widget.shadow',
]);

/** A theme's colors cut to the ones normie uses, so the list of themes stays small. */
export function previewColors(colors: Readonly<Record<string, string>>): Record<string, string> {
  return Object.fromEntries(Object.entries(colors).filter(([k]) => TOKEN_KEYS.has(k) || k.startsWith('terminal.ansi')));
}

export const COLOR_MODES = ['system', 'light', 'dark'] as const;
export type ColorMode = (typeof COLOR_MODES)[number];

/** How the user picked: a grouped Theme and a Color Mode (System, Light, or Dark). */
export type ThemeChoice = {
  theme: string;
  mode: ColorMode;
};

export const DEFAULT_THEME = 'normie';
export const DEFAULT_LIGHT = 'normie-light';
export const DEFAULT_DARK = 'normie-dark';
export const DEFAULT_CHOICE: ThemeChoice = { theme: DEFAULT_THEME, mode: 'system' };

const groupIdFor = (fileId: string): string => BUNDLED_THEME_GROUPS.find((g) => g.light === fileId || g.dark === fileId)?.id ?? fileId;

/** A choice from settings.json (migrating pre-grouping formats), or the default when missing or malformed. */
export function choiceFrom(v: unknown): ThemeChoice {
  if (typeof v !== 'object' || v === null) {
    return DEFAULT_CHOICE;
  }
  if ('theme' in v && typeof v.theme === 'string' && v.theme.trim()) {
    const mode = 'mode' in v ? (COLOR_MODES.find((m) => m === v.mode) ?? 'system') : 'system';
    return { theme: v.theme.trim(), mode };
  }
  if ('mode' in v) {
    if (v.mode === 'fixed' && 'id' in v && typeof v.id === 'string' && v.id.trim()) {
      const id = v.id.trim();
      const group = BUNDLED_THEME_GROUPS.find((g) => g.light === id || g.dark === id);
      if (group) {
        return { theme: group.id, mode: group.light === id ? 'light' : 'dark' };
      }
      return { theme: id, mode: 'system' };
    }
    if (v.mode === 'system') {
      const light = 'light' in v && typeof v.light === 'string' && v.light.trim() ? groupIdFor(v.light.trim()) : DEFAULT_THEME;
      const dark = 'dark' in v && typeof v.dark === 'string' && v.dark.trim() ? groupIdFor(v.dark.trim()) : DEFAULT_THEME;
      const theme = light === dark ? light : dark !== DEFAULT_THEME ? dark : light !== DEFAULT_THEME ? light : DEFAULT_THEME;
      return { theme, mode: 'system' };
    }
  }
  return DEFAULT_CHOICE;
}

/** The theme on screen, the Theme it belongs to, the choice that picked it, and any fallback reason. */
export interface ActiveTheme {
  theme: ResolvedTheme;
  themeId: string;
  themeName: string;
  choice: ThemeChoice;
  problem?: string;
}

export interface ThemeList {
  themes: Array<ThemeSummary>;
  /** Files that couldn't be used, and why: shown like the other data-folder files' problems. */
  problems: Array<string>;
}

/** The theme chosen before themes were files (kept in the window's storage): the Theme choice that keeps that look. */
export function legacyChoice(old: unknown): ThemeChoice | undefined {
  if (old === 'mocha') {
    return { theme: 'catppuccin', mode: 'dark' };
  }
  if (old === 'latte') {
    return { theme: 'catppuccin', mode: 'light' };
  }
  if (old === 'system') {
    return { theme: 'catppuccin', mode: 'system' };
  }
  return undefined;
}
