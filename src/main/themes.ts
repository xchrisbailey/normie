// Themes on disk: the ones bundled in the app (assets/themes) and the user's own (themes/ in the data folder, picked
// up without a restart, like splits.json). A user file with a bundled theme's name replaces it. Reading and parsing
// is in core/vscode-theme; this file only finds the files.
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { errorMessage } from '../core/errors';
import { BUNDLED_THEME_GROUPS, DEFAULT_DARK, DEFAULT_LIGHT, DEFAULT_THEME, groupThemes, previewColors, resolveTheme } from '../core/vscode-theme';
import type { ResolvedTheme, ThemeChoice, ThemeFileSummary, ThemeList } from '../core/vscode-theme';

export class ThemeStore {
  constructor(
    private readonly bundledDir: string,
    private readonly userDir: string,
  ) {}

  /** Every grouped Theme that loads, sorted by name, and the files that didn't. */
  list(): ThemeList {
    const loaded: Array<ThemeFileSummary> = [];
    const problems: Array<string> = [];
    for (const [id, source] of this.ids()) {
      try {
        const t = this.resolve(id);
        loaded.push({ id, name: t.name, type: t.type, source, colors: previewColors(t.colors) });
      } catch (error) {
        problems.push(`themes/${id}.json ${errorMessage(error)}`);
      }
    }
    return { themes: groupThemes(loaded), problems };
  }

  /** A theme file by id, merged over the themes it includes. Throws when it's missing or broken. */
  resolve(id: string): ResolvedTheme {
    return resolveTheme(id, (ref, from) => {
      const file = from ? this.includePath(ref, from) : this.fileOf(ref);
      if (!file || !existsSync(file)) {
        throw new Error(from ? `includes ${ref}, which isn't there` : `there's no theme ${ref}`);
      }
      return { text: readFileSync(file, 'utf8'), ref: file };
    });
  }

  /**
   * The file a Theme choice resolves to right now (`systemDark`: the system is in dark mode). Single-mode Themes
   * render in their available mode without changing the choice. A missing or broken theme falls back to Normie's own
   * for its side, with the reason.
   */
  active(choice: ThemeChoice, systemDark: boolean) {
    const wantDark = choice.mode === 'dark' ? true : choice.mode === 'light' ? false : systemDark;
    const { fileId, themeId, themeName } = this.pickTarget(choice.theme, wantDark);
    try {
      return { theme: this.resolve(fileId), themeId, themeName, problem: undefined };
    } catch (error) {
      const fallback = wantDark ? DEFAULT_DARK : DEFAULT_LIGHT;
      return {
        theme: this.resolve(fallback),
        themeId: DEFAULT_THEME,
        themeName: 'Normie',
        problem: `Theme ${choice.theme} ${errorMessage(error)}; using ${fallback}`,
      };
    }
  }

  /** Whether a theme file id exists on disk. */
  has(id: string) {
    return this.fileOf(id) !== undefined;
  }

  /** Whether a grouped Theme id (or legacy file id) exists in the catalog. */
  hasTheme(id: string): boolean {
    if (this.has(id)) {
      return true;
    }
    if (BUNDLED_THEME_GROUPS.some((g) => g.id === id && (this.has(g.light) || this.has(g.dark)))) {
      return true;
    }
    return this.list().themes.some((t) => t.id === id);
  }

  private pickTarget(id: string, wantDark: boolean) {
    const group = BUNDLED_THEME_GROUPS.find((g) => g.id === id);
    if (group) {
      const primary = wantDark ? group.dark : group.light;
      const secondary = wantDark ? group.light : group.dark;
      const fileId = this.has(primary) || !this.has(secondary) ? primary : secondary;
      return { fileId, themeId: group.id, themeName: group.name };
    }
    const all = this.list().themes;
    const found = all.find((t) => t.id === id) ?? all.find((t) => t.light?.id === id || t.dark?.id === id);
    if (found) {
      const variant = wantDark ? (found.dark ?? found.light) : (found.light ?? found.dark);
      if (variant) {
        return { fileId: variant.id, themeId: found.id, themeName: found.name };
      }
    }
    return { fileId: id, themeId: id, themeName: id };
  }

  private ids(): Map<string, ThemeFileSummary['source']> {
    const ids = new Map<string, ThemeFileSummary['source']>();
    for (const [dir, source] of [
      [this.bundledDir, 'bundled'],
      [this.userDir, 'user'],
    ] as const) {
      for (const name of jsonFiles(dir)) {
        ids.set(name.slice(0, -'.json'.length), source);
      }
    }
    return ids;
  }

  private fileOf(id: string): string | undefined {
    if (!/^[\w.-]+$/.test(id)) {
      return undefined;
    }
    for (const dir of [this.userDir, this.bundledDir]) {
      const file = path.join(dir, `${id}.json`);
      if (existsSync(file)) {
        return file;
      }
    }
    return undefined;
  }

  /** An `include` resolves next to the file that includes it, and never outside the two theme folders. */
  private includePath(ref: string, from: string): string | undefined {
    const file = path.resolve(path.dirname(from), ref);
    return [this.userDir, this.bundledDir].some((dir) => file.startsWith(path.resolve(dir) + path.sep)) ? file : undefined;
  }
}

function jsonFiles(dir: string): Array<string> {
  try {
    return readdirSync(dir).filter((n) => /^[\w.-]+\.json$/.test(n));
  } catch {
    return [];
  }
}
