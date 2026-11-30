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
  EMPTY_THEME_TOKENS,
  effectiveSidebarHex,
  resolveAccountCustomTokens,
  resolvedRootTokens,
  type ThemeCustomTokens,
} from "./custom-palette.ts";
import { PALETTE_TOKEN_NAMES, PALETTES, type PalettePreset, paletteTokens } from "./palette.ts";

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
  /** True while the account still stores the legacy flat `tokens` field (cleared on next save). */
  readonly hasLegacyCustomTokens: boolean;
  /** The workspace's welcome card was put away from Home (`appearancePreferences.welcome`). */
  readonly welcomeDismissed: boolean;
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
  hasLegacyCustomTokens: false,
  welcomeDismissed: false,
};

let current: Appearance = DEFAULTS;

let accountPreferences: AppearancePreferences | null = null;

let overrides: Partial<PersonalAppearance> = {};

let unsavedOverrides: DeviceChange = {};

export type { PersonalAppearance };

let appliedTokens: readonly string[] = [];

/** Colours the palette editor is trying out, shown over the account's until saved or dropped. */
let previewTokens: ThemeCustomTokens | null = null;

/** The editor instance whose preview is on screen: only it may end the preview. */
let previewOwner: symbol | null = null;

/** Set while `baseTokenColours` reads the page without any custom colour. */
let customTokensLifted = false;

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

/**
 * Sets the custom palette's colours (and derived companion tokens) on <html> as `light-dark()`
 * pairs over the preset's: the editor's preview while it has one, else the account's. A palette
 * chosen on this device leaves both out.
 */
function writeCustomTokens(): void {
  const root = document.documentElement;
  const palette = paletteTokens(current.palette);

  for (const name of appliedTokens) {
    const preset = palette.get(name);

    if (preset !== undefined) root.style.setProperty(name, preset);
    else root.style.removeProperty(name);
  }

  const custom =
    overrides.palette === undefined && !customTokensLifted
      ? (previewTokens ?? resolveAccountCustomTokens(personalAppearance(accountPreferences)))
      : EMPTY_THEME_TOKENS;

  const resolved = resolvedRootTokens(custom, current.palette);

  appliedTokens = [...resolved.keys()];

  for (const [name, value] of resolved) root.style.setProperty(name, value);

  if (!customTokensLifted) writeThemeColor(current.theme, custom);
}

/**
 * Shows `tokens` as the custom palette on this device while the editor `owner` tries them out,
 * without saving them.
 */
export function previewCustomTokens(tokens: ThemeCustomTokens, owner: symbol): void {
  previewTokens = tokens;
  previewOwner = owner;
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

function computedColour(probe: HTMLElement): string {
  return getComputedStyle(probe).color;
}

/**
 * Each of `names` as the page paints it in the light and the dark theme without any custom
 * colour: the palette's tokens over the stylesheet's, under the workspace's custom CSS. A hidden
 * probe takes each token as its `color` (so `light-dark()` resolves against the probe's own
 * `color-scheme`) while the custom colours are lifted off <html>, all before the next paint.
 */
export function baseTokenColours(
  names: readonly string[],
  read: (probe: HTMLElement) => string = computedColour,
): Readonly<Record<ResolvedTheme, ReadonlyMap<string, string>>> {
  const probe = document.createElement("span");
  const colours = { light: new Map<string, string>(), dark: new Map<string, string>() };

  probe.hidden = true;
  document.body.append(probe);
  customTokensLifted = true;
  writeCustomTokens();

  try {
    for (const theme of ["light", "dark"] as const) {
      probe.style.colorScheme = theme;

      for (const name of names) {
        probe.style.color = `var(${name})`;
        colours[theme].set(name, read(probe));
      }
    }
  } finally {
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
): void {
  const sidebar = effectiveSidebarHex(
    overrides.palette === undefined ? custom : EMPTY_THEME_TOKENS,
    current.palette,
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
    hasLegacyCustomTokens: account?.tokens !== undefined,
    welcomeDismissed: account?.welcome === "dismissed",
  };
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

export function showAccountPreferences(preferences: AppearancePreferences | null): void {
  accountPreferences = preferences;
  transition(() => commit(current));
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

function subscribe(onChange: () => void): () => void {
  const media = "matchMedia" in window ? window.matchMedia(DARK_QUERY) : null;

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

  return "matchMedia" in window && window.matchMedia(DARK_QUERY).matches ? "dark" : "light";
}

export function useResolvedTheme(): ResolvedTheme {
  return useSyncExternalStore(subscribe, resolvedTheme, () => "light");
}
