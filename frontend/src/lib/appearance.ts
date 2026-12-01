import { useSyncExternalStore } from "react";
import {
  appearanceBoot,
  type PersonalAppearance,
  personalAppearance,
} from "../api/schema/appearance.ts";
import type { AppearancePreferences } from "../gen/AppearancePreferences.ts";
import type { TextSize } from "../gen/TextSize.ts";
import { prefersReducedMotion } from "../motion/reduced-motion.ts";
import {
  type CustomTokens,
  DERIVATION_BASE_TOKENS,
  EMPTY_THEME_TOKENS,
  effectiveSidebarHex,
  type Paint,
  type PartialThemeCustomTokens,
  parseComputed,
  resolveAccountCustomTokens,
  resolvedThemeTokens,
  type ThemeBaseOverrides,
  type ThemeCustomTokens,
} from "./custom-palette.ts";
import { PALETTE_TOKEN_NAMES, PALETTES, type PalettePreset, paletteTokens } from "./palette.ts";
import { onWorkspaceStylesChange } from "./workspace-styles.ts";

/**
 * Appearance lives as attributes on <html> (`data-theme`, `data-text-size`, `data-density`,
 * `data-motion`), which is all the stylesheets read. "system" removes `data-theme` and the OS
 * setting decides.
 *
 * The theme on screen comes from, in order:
 * 1. a theme pinned on this device (Settings → Appearance → This device), when there is one;
 * 2. the account's theme, from the inline boot JSON and from `/me` after;
 * 3. the OS setting.
 * Text size is the account's alone. Density, motion, the colour palette (`data-palette`, its
 * tokens set on <html>) and the font (`data-font`) follow the account unless this device overrides them.
 *
 * Only this device's own choices (the pin, density, motion, palette, font) are stored, under one
 * localStorage key: never the account's, so the next person to sign in on this browser doesn't
 * inherit them. index.html's blocking script applies the stored choices and the inline boot's
 * before the stylesheet paints.
 */
export type ThemePreference = "system" | "light" | "dark";

export type DensityPreference = "comfortable" | "compact";

export type MotionPreference = "system" | "reduce" | "full";

export type ResolvedTheme = "light" | "dark";

/** Inter is Smartfire's own; the rest are self-hosted presets (typography.css). */
export type FontPreset = "inter" | "system" | "atkinson" | "serif" | "mono";

export type { PalettePreset, TextSize };

/** The appearance an account carries (boot, `/me`, the settings page). */
export interface AccountAppearance {
  readonly theme: ThemePreference;
  readonly textSize: TextSize;
  readonly appearancePreferences?: AppearancePreferences | null;
}

export interface Appearance {
  /** The theme on screen: this device's pin, else the account's. */
  readonly theme: ThemePreference;
  /** A theme pinned on this device, over the account's; `null` follows the account. */
  readonly themeOverride: ThemePreference | null;
  readonly accountTheme: ThemePreference;
  readonly textSize: TextSize;
  readonly density: DensityPreference;
  readonly motion: MotionPreference;
  readonly palette: PalettePreset;
  readonly font: FontPreset;
  readonly personalOverride: boolean;
  /** The account's per-theme custom palette colours (resolved from light/dark/legacy tokens). */
  readonly customTokens: ThemeCustomTokens;
  /** The workspace's welcome card was put away from Home (`appearancePreferences.welcome`). */
  readonly welcomeDismissed: boolean;
  /** Whether plain Enter sends a message (default `true`); when `false`, Mod+Enter sends. */
  readonly enterToSend: boolean;
  /** Whether typed emoticons like `:)` convert to emoji automatically (default `true`). */
  readonly autoConvertEmoticons: boolean;
}

const STORAGE_KEY = "smartfire.appearance";

const THEMES: readonly ThemePreference[] = ["system", "light", "dark"];

const DENSITIES: readonly DensityPreference[] = ["comfortable", "compact"];

const MOTIONS: readonly MotionPreference[] = ["system", "reduce", "full"];

const PALETTE_VALUES: readonly PalettePreset[] = PALETTES.map((palette) => palette.value);

const FONTS: readonly FontPreset[] = ["inter", "system", "atkinson", "serif", "mono"];

function pick<T extends string>(options: readonly T[], value: string | undefined): T | null {
  return options.find((option) => option === value) ?? null;
}

const DEFAULTS: Appearance = {
  theme: "system",
  themeOverride: null,
  accountTheme: "system",
  textSize: "default",
  density: "comfortable",
  motion: "system",
  palette: "smartfire",
  font: "inter",
  personalOverride: false,
  customTokens: EMPTY_THEME_TOKENS,
  welcomeDismissed: false,
  enterToSend: true,
  autoConvertEmoticons: true,
};

let current: Appearance = DEFAULTS;

let accountPreferences: AppearancePreferences | null = null;

let overrides: Partial<PersonalAppearance> = {};

let unsavedOverrides: DeviceChange = {};

export type { PersonalAppearance };

let appliedTokens: readonly string[] = [];

/** Per-theme colours the palette editor is trying out; omitted themes follow the account's. */
let previewTokens: PartialThemeCustomTokens | null = null;

/** The editor instance whose preview is on screen: only it may end the preview. */
let previewOwner: symbol | null = null;

/** Set while `baseTokenColours` reads the page without any custom colour. */
let customTokensLifted = false;

let colorSchemeMedia: MediaQueryList | null = null;

const listeners = new Set<() => void>();

function writeAttributes(appearance: Appearance): void {
  const root = document.documentElement;
  const { dataset } = root;
  root.style.setProperty(
    "color-scheme",
    appearance.theme === "system" ? "light dark" : appearance.theme,
  );

  if (appearance.theme === "system") {
    delete dataset.theme;
  } else {
    dataset.theme = appearance.theme;
  }

  dataset.textSize = appearance.textSize;

  if (appearance.density === "comfortable") {
    delete dataset.density;
  } else {
    dataset.density = appearance.density;
  }

  if (appearance.motion === "system") {
    delete dataset.motion;
  } else {
    dataset.motion = appearance.motion;
  }

  if (appearance.font === "inter") {
    delete dataset.font;
    root.style.removeProperty("--font-sans");
    root.style.removeProperty("--font-features");
  } else {
    dataset.font = appearance.font;
    root.style.setProperty("--font-sans", `var(--font-preset-${appearance.font})`);
    root.style.setProperty("--font-features", "normal");
  }

  writePalette(appearance.palette);
  writeCustomTokens();
}

function adoptBootCustomTokens(root: HTMLElement): void {
  const handoff = root.dataset.bootCustomTokens;

  if (handoff === undefined) return;

  delete root.dataset.bootCustomTokens;

  const names = handoff.split(" ").filter((name) => name.startsWith("--"));

  if (names.length > 0) {
    appliedTokens = [...new Set([...appliedTokens, ...names])];
  }
}

const SIDEBAR_THEME_COLOR_TOKENS = ["--bg-app", "--bg-sidebar"] as const;

const VAR_ALIAS_RE = /^var\(\s*(--[\w-]+)\s*(?:,\s*(.+))?\)$/;

function sampleActiveBasePaints(
  names: readonly string[],
  activeTheme: ResolvedTheme,
): ReadonlyMap<string, Paint> | undefined {
  if (document.body === null) return undefined;

  const probe = document.createElement("span");
  const paints = new Map<string, Paint>();

  probe.hidden = true;
  probe.style.colorScheme = activeTheme;
  document.body.append(probe);

  try {
    for (const name of names) {
      probe.style.color = `var(${name})`;
      const raw = computedColour(probe, name);
      const parsed = raw === "" ? null : parseComputed(raw);

      if (parsed !== null) paints.set(name, parsed);
    }
  } finally {
    probe.remove();
  }

  return paints.size > 0 ? paints : undefined;
}

function activeThemeOverrides(
  activeTheme: ResolvedTheme,
  paints: ReadonlyMap<string, Paint> | undefined,
): ThemeBaseOverrides | undefined {
  if (paints === undefined) return undefined;

  return activeTheme === "light" ? { light: paints } : { dark: paints };
}

/**
 * Sets the active resolved theme's custom colours (and derived companion tokens) on <html>: the
 * editor's per-theme preview over the account's, leaving untouched themes completely clean so
 * workspace custom CSS and all 61 server-accepted tokens cascade normally. Explicit custom tokens
 * are applied before sampling uncustomised base paints so workspace `var(--...)` aliases on `:root`
 * re-evaluate before companion derivation runs. A palette chosen on this device leaves both out.
 */
function writeCustomTokens(): void {
  const root = document.documentElement;
  const palette = paletteTokens(current.palette);

  adoptBootCustomTokens(root);

  for (const name of appliedTokens) {
    const preset = palette.get(name);

    if (preset !== undefined) root.style.setProperty(name, preset);
    else root.style.removeProperty(name);
  }

  const accountCustom = resolveAccountCustomTokens(personalAppearance(accountPreferences));

  const custom: ThemeCustomTokens =
    overrides.palette === undefined && !customTokensLifted
      ? {
          light: previewTokens?.light ?? accountCustom.light,
          dark: previewTokens?.dark ?? accountCustom.dark,
        }
      : EMPTY_THEME_TOKENS;

  const activeTheme = resolvedTheme();
  const activeCustom = custom[activeTheme];
  const explicitEntries = Object.entries(activeCustom);

  if (!customTokensLifted && explicitEntries.length > 0) {
    for (const [name, value] of explicitEntries) root.style.setProperty(name, value);

    appliedTokens = explicitEntries.map(([name]) => name);

    const uncustomisedBases = DERIVATION_BASE_TOKENS.filter(
      (name) => !Object.hasOwn(activeCustom, name),
    );

    const activeBases =
      uncustomisedBases.length > 0
        ? sampleActiveBasePaints(uncustomisedBases, activeTheme)
        : undefined;

    const resolved = resolvedThemeTokens(custom, current.palette, activeTheme, activeBases);

    appliedTokens = [...resolved.keys()];

    for (const [name, value] of resolved) root.style.setProperty(name, value);

    writeThemeColor(current.theme, custom, activeThemeOverrides(activeTheme, activeBases));

    return;
  }

  appliedTokens = [];

  if (!customTokensLifted) {
    const sidebarPaints = sampleActiveBasePaints(SIDEBAR_THEME_COLOR_TOKENS, activeTheme);

    writeThemeColor(current.theme, custom, activeThemeOverrides(activeTheme, sidebarPaints));
  }
}

/**
 * Shows `tokens` (for whichever theme(s) are present) as the custom palette on this device while
 * the editor `owner` tries them out, without saving them. Omitted themes continue to follow the
 * account's latest snapshot.
 */
export function previewCustomTokens(tokens: PartialThemeCustomTokens, owner: symbol): void {
  previewTokens = tokens;
  previewOwner = owner;
  writeCustomTokens();
}

/**
 * Updates the active preview only if `owner` still owns it, so a completed save from an unmounted
 * or superseded editor can never replace a newer editor's live preview.
 */
export function refreshCustomTokenPreview(tokens: PartialThemeCustomTokens, owner: symbol): void {
  if (previewOwner !== owner) return;

  previewTokens = tokens;
  writeCustomTokens();
}

/**
 * Goes back to the account's custom palette, if `owner`'s preview is still the one on screen: an
 * editor closed with a save in flight can't end the preview of the one opened after it.
 */
export function endCustomTokenPreview(owner: symbol): void {
  if (previewOwner !== owner) return;

  previewTokens = null;
  previewOwner = null;
  writeCustomTokens();
}

function resolveDeclaredVar(styles: CSSStyleDeclaration, raw: string): string {
  let value = raw.trim();
  const seen = new Set<string>();

  while (value !== "") {
    const match = VAR_ALIAS_RE.exec(value);

    if (match === null) return value;

    const [, target = "", fallback = ""] = match;

    if (seen.has(target)) return "";
    seen.add(target);

    const next = styles.getPropertyValue(target).trim();

    value = next !== "" ? next : fallback.trim();
  }

  return "";
}

function computedColour(probe: HTMLElement, name: string): string {
  const rootStyles = getComputedStyle(document.documentElement);
  const declared = rootStyles.getPropertyValue(name).trim();

  if (declared === "") return "";

  const resolved = getComputedStyle(probe).color;

  if (resolved !== "" && !resolved.includes("var(")) return resolved;

  return resolveDeclaredVar(rootStyles, declared);
}

/**
 * Each of `names` as the page paints it in the light and the dark theme: the palette's tokens over
 * the stylesheet's, under the workspace's custom CSS. When `customOverrides` are given, each
 * theme's explicit custom tokens are applied onto `:root` before probing non-overridden tokens so
 * workspace `var(--...)` aliases resolve identically to runtime. The active theme is probed first
 * with `:root`'s real attributes untouched (so `:root:not([data-theme])` rules keep matching in
 * `system` mode); `:root` is only temporarily toggled for the inactive theme, synchronously inside
 * `try/finally` before the next paint.
 */
export function baseTokenColours(
  names: readonly string[],
  read: (probe: HTMLElement, name: string) => string = computedColour,
  customOverrides?: PartialThemeCustomTokens,
): Readonly<Record<ResolvedTheme, ReadonlyMap<string, string>>> {
  const root = document.documentElement;
  const palette = paletteTokens(current.palette);
  const probe = document.createElement("span");
  const colours = { light: new Map<string, string>(), dark: new Map<string, string>() };
  const active = resolvedTheme();
  const inactive: ResolvedTheme = active === "light" ? "dark" : "light";
  const previousTheme = root.dataset.theme;
  const previousScheme = root.style.getPropertyValue("color-scheme");
  const previousSchemePriority = root.style.getPropertyPriority("color-scheme");

  const applyOverrides = (themeOverrides: CustomTokens | undefined): readonly string[] => {
    if (themeOverrides === undefined) return [];

    const applied: string[] = [];

    for (const [name, value] of Object.entries(themeOverrides)) {
      root.style.setProperty(name, value);
      applied.push(name);
    }

    return applied;
  };

  const clearOverrides = (applied: readonly string[]): void => {
    for (const name of applied) {
      const preset = palette.get(name);

      if (preset !== undefined) root.style.setProperty(name, preset);
      else root.style.removeProperty(name);
    }
  };

  const probeScheme = (scheme: ResolvedTheme): readonly string[] => {
    const themeOverrides = customOverrides?.[scheme];
    const applied = applyOverrides(themeOverrides);

    probe.style.colorScheme = scheme;

    for (const name of names) {
      if (themeOverrides !== undefined && Object.hasOwn(themeOverrides, name)) continue;

      probe.style.color = `var(${name})`;
      colours[scheme].set(name, read(probe, name));
    }

    return applied;
  };

  probe.hidden = true;
  document.body.append(probe);
  customTokensLifted = true;
  writeCustomTokens();

  let temporaryOverrides: readonly string[] = [];

  try {
    temporaryOverrides = probeScheme(active);
    clearOverrides(temporaryOverrides);
    temporaryOverrides = [];

    root.dataset.theme = inactive;
    root.style.setProperty("color-scheme", inactive);
    temporaryOverrides = probeScheme(inactive);
  } finally {
    clearOverrides(temporaryOverrides);

    if (previousTheme === undefined) {
      delete root.dataset.theme;
    } else {
      root.dataset.theme = previousTheme;
    }

    if (previousScheme === "") {
      root.style.removeProperty("color-scheme");
    } else {
      root.style.setProperty("color-scheme", previousScheme, previousSchemePriority);
    }

    customTokensLifted = false;
    writeCustomTokens();
    probe.remove();
  }

  return colours;
}

/**
 * Points index.html's two `theme-color` metas at the theme on screen and keeps each scheme's
 * colour aligned with the effective sidebar background (`--bg-sidebar`).
 */
function writeThemeColor(
  theme: ThemePreference,
  custom: ThemeCustomTokens = current.customTokens,
  baseOverrides?: ThemeBaseOverrides,
): void {
  const sidebar = effectiveSidebarHex(
    overrides.palette === undefined ? custom : EMPTY_THEME_TOKENS,
    current.palette,
    overrides.palette === undefined || overrides.palette === "smartfire"
      ? baseOverrides
      : undefined,
  );

  for (const meta of document.querySelectorAll<HTMLMetaElement>(
    'meta[name="theme-color"][data-scheme]',
  )) {
    const scheme = meta.dataset.scheme;

    if (scheme === "light" || scheme === "dark") {
      meta.content = sidebar[scheme];
    }

    meta.media =
      theme === "system"
        ? `(prefers-color-scheme: ${scheme})`
        : theme === scheme
          ? "all"
          : "not all";
  }
}

/**
 * Sets the palette's tokens on <html> (through the CSSOM, which the shell's CSP allows), over the
 * stylesheet's and the workspace's custom CSS; Smartfire's own palette removes them.
 */
function writePalette(palette: PalettePreset): void {
  const root = document.documentElement;
  const tokens = paletteTokens(palette);

  if (palette === "smartfire") {
    delete root.dataset.palette;
  } else {
    root.dataset.palette = palette;
  }

  for (const name of PALETTE_TOKEN_NAMES) {
    const value = tokens.get(name);

    if (value === undefined) {
      root.style.removeProperty(name);
    } else {
      root.style.setProperty(name, value);
    }
  }
}

/** Shows `next` (the theme on screen recomputed) and tells the hooks. */
function commit(next: Omit<Appearance, "theme">): void {
  const account = personalAppearance(accountPreferences);
  current = {
    ...next,
    theme: next.themeOverride ?? next.accountTheme,
    palette: overrides.palette ?? account?.palette ?? DEFAULTS.palette,
    font: overrides.font ?? account?.font ?? DEFAULTS.font,
    density: overrides.density ?? account?.density ?? DEFAULTS.density,
    motion: overrides.motion ?? account?.motion ?? DEFAULTS.motion,
    personalOverride: Object.keys(overrides).length > 0,
    customTokens: resolveAccountCustomTokens(account),
    welcomeDismissed: account?.welcome === "dismissed",
    enterToSend: account?.enterToSend ?? DEFAULTS.enterToSend,
    autoConvertEmoticons: account?.autoConvertEmoticons ?? DEFAULTS.autoConvertEmoticons,
  };
  ensureColorSchemeListener();
  writeAttributes(current);

  for (const listener of listeners) {
    listener();
  }
}

/** Runs `change`, cross-fading the page where View Transitions exist and motion is allowed. */
function transition(change: () => void): void {
  if ("startViewTransition" in document && !prefersReducedMotion()) {
    document.startViewTransition(change);

    return;
  }

  change();
}

/**
 * The text fields of the JSON object in `json`, as index.html's blocking script reads them: a
 * corrupted `["dark"]` (which `String` would turn into "dark") is no choice in either place, and
 * JSON that isn't an object has none. Throws on JSON that doesn't parse.
 */
function textFields(json: string): Map<string, string> {
  const parsed: unknown = JSON.parse(json);

  return parsed instanceof Object
    ? new Map(
        Object.entries(parsed).flatMap(([key, field]): [string, string][] =>
          String(field) === field ? [[key, field]] : [],
        ),
      )
    : new Map();
}

function readStored(): Map<string, string> {
  let saved: Map<string, string>;

  try {
    saved = textFields(localStorage.getItem(STORAGE_KEY) ?? "null");
  } catch {
    saved = new Map();
  }

  for (const [key, value] of Object.entries(unsavedOverrides)) {
    if (value === null) saved.delete(key);
    else saved.set(key, value);
  }

  return saved;
}

function applyDeviceOverrides(saved: Map<string, string>): void {
  overrides = {};
  const palette = pick(PALETTE_VALUES, saved.get("palette"));
  const font = pick(FONTS, saved.get("font"));
  const density = pick(DENSITIES, saved.get("density"));
  const motion = pick(MOTIONS, saved.get("motion"));

  if (palette !== null) overrides = { ...overrides, palette };

  if (font !== null) overrides = { ...overrides, font };

  if (density !== null) overrides = { ...overrides, density };

  if (motion !== null) overrides = { ...overrides, motion };

  commit({ ...current, themeOverride: pick(THEMES, saved.get("themeOverride")) });
}

type DeviceChange = {
  readonly themeOverride?: ThemePreference | null;
  readonly palette?: PalettePreset | null;
  readonly font?: FontPreset | null;
  readonly density?: DensityPreference | null;
  readonly motion?: MotionPreference | null;
};

function changeDeviceOverrides(change: DeviceChange): void {
  const saved = readStored();

  for (const [key, value] of Object.entries(change)) {
    if (value === null) saved.delete(key);
    else saved.set(key, value);
  }

  applyDeviceOverrides(saved);

  try {
    localStorage.setItem(
      STORAGE_KEY,
      JSON.stringify({ themeOverride: current.themeOverride, ...overrides }),
    );
    unsavedOverrides = {};
  } catch {
    // Keep failed edits, including removals, over stale storage and other tabs' changes.
    unsavedOverrides = { ...unsavedOverrides, ...change };
  }
}

window.addEventListener("storage", (event) => {
  if (event.storageArea === localStorage && (event.key === STORAGE_KEY || event.key === null)) {
    applyDeviceOverrides(readStored());
  }
});

/** The account's theme and size in the shell's inline boot JSON, when it has one. */
function readInlineBoot(): Partial<AccountAppearance> {
  const text = document.getElementById("boot")?.textContent;

  if (text === undefined || text === null || text === "") {
    return {};
  }

  return appearanceBoot(text);
}

/**
 * Takes over what index.html's blocking script painted, before the first render: the account's
 * choices from the inline boot JSON (the Vite page without one follows the OS until boot loads),
 * under this device's pinned theme. Anything else an earlier version stored (a bare `theme`, an
 * `accountTheme`) was some account's, so it is dropped rather than shown to whoever is here now.
 */
export function restoreAppearance(): void {
  const saved = readStored();
  const boot = readInlineBoot();
  accountPreferences = boot.appearancePreferences ?? null;
  current = {
    ...DEFAULTS,
    accountTheme: boot.theme ?? "system",
    textSize: boot.textSize ?? "default",
  };
  applyDeviceOverrides(saved);
}

/**
 * The account's appearance, as boot, `/me` or a settings save reports it. A theme pinned on this
 * device stays on screen.
 */
export function applyAccountAppearance(account: AccountAppearance): void {
  if (
    current.accountTheme === account.theme &&
    current.textSize === account.textSize &&
    accountPreferences === account.appearancePreferences
  ) {
    return;
  }

  accountPreferences = account.appearancePreferences ?? null;
  commit({ ...current, accountTheme: account.theme, textSize: account.textSize });
}

export function accountPreferencesSnapshot(): AppearancePreferences | null {
  return accountPreferences;
}

/**
 * The account's latest resolved custom tokens, read directly from `accountPreferences` rather than
 * the View-Transition-lagged `current.customTokens` so reconciliation never sees stale optimistic
 * tokens while a rollback transition is still queued.
 */
export function accountCustomTokensSnapshot(): ThemeCustomTokens {
  return resolveAccountCustomTokens(personalAppearance(accountPreferences));
}

export function showAccountPreferences(
  preferences: AppearancePreferences | null,
  animate = true,
): void {
  accountPreferences = preferences;

  if (animate) {
    transition(() => commit(current));
  } else {
    commit(current);
  }
}

export function setPersonalAppearanceOverride(enabled: boolean): void {
  const change = enabled
    ? {
        palette: current.palette,
        font: current.font,
        density: current.density,
        motion: current.motion,
      }
    : { palette: null, font: null, density: null, motion: null };

  transition(() => changeDeviceOverrides(change));
}

/** A theme the person just chose for their account: shown at once, cross-fading. */
export function showAccountTheme(theme: ThemePreference): void {
  transition(() => commit({ ...current, accountTheme: theme }));
}

/** A text size the person just chose for their account: shown at once. */
export function showTextSize(textSize: TextSize): void {
  commit({ ...current, textSize });
}

/** Pins `theme` on this device over the account's, or (`null`) follows the account again. */
export function setThemeOverride(theme: ThemePreference | null): void {
  transition(() => changeDeviceOverrides({ themeOverride: theme }));
}

export function setDensity(density: DensityPreference): void {
  changeDeviceOverrides({ density });
}

export function setMotion(motion: MotionPreference): void {
  changeDeviceOverrides({ motion });
}

/** Paints this device in `palette`, cross-fading like a theme change. */
export function setPalette(palette: PalettePreset): void {
  transition(() => changeDeviceOverrides({ palette }));
}

export function setFont(font: FontPreset): void {
  changeDeviceOverrides({ font });
}

const DARK_QUERY = "(prefers-color-scheme: dark)";

function matchDarkQuery(): MediaQueryList | null {
  return window.matchMedia?.(DARK_QUERY) ?? null;
}

function onColorSchemeChange(): void {
  if (!customTokensLifted && current.theme === "system") {
    writeCustomTokens();
  }
}

/** Keeps active-theme custom tokens in sync whenever the OS flips light/dark under "system". */
function ensureColorSchemeListener(): void {
  const media = matchDarkQuery();

  if (media === null || media === colorSchemeMedia) return;

  colorSchemeMedia?.removeEventListener("change", onColorSchemeChange);
  colorSchemeMedia = media;
  colorSchemeMedia.addEventListener("change", onColorSchemeChange);
}

ensureColorSchemeListener();

onWorkspaceStylesChange(() => {
  if (!customTokensLifted) writeCustomTokens();
});

function subscribe(onChange: () => void): () => void {
  const media = matchDarkQuery();

  listeners.add(onChange);
  media?.addEventListener("change", onChange);

  return () => {
    listeners.delete(onChange);
    media?.removeEventListener("change", onChange);
  };
}

/** Calls `listener` each time the appearance is applied again; answers the unsubscribe. */
export function onAppearanceChange(listener: () => void): () => void {
  listeners.add(listener);

  return () => listeners.delete(listener);
}

/** The appearance as last applied. */
export function appearanceSnapshot(): Appearance {
  return current;
}

export function useAppearance(): Appearance {
  return useSyncExternalStore(subscribe, appearanceSnapshot, () => DEFAULTS);
}

/** The theme actually on screen: the pinned one, or the OS preference under "system". */
export function resolvedTheme(): ResolvedTheme {
  const pinned = document.documentElement.dataset.theme;

  if (pinned === "light" || pinned === "dark") {
    return pinned;
  }

  return matchDarkQuery()?.matches ? "dark" : "light";
}

export function useResolvedTheme(): ResolvedTheme {
  return useSyncExternalStore(subscribe, resolvedTheme, () => "light");
}
