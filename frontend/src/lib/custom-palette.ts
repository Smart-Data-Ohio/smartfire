import { composite, contrastRatio, oklchToRgb, parseOklch, type Rgb } from "./color.ts";
import {
  type BaseColourTable,
  type CustomTokens,
  createCustomPaletteResolver,
  type LegacyTokenScope,
  type Paint,
  type PaletteTheme,
  type PartialThemeCustomTokens,
  type PresetTokenTable,
  type StoredCustomTokens,
  type ThemeBaseOverrides,
  type ThemeCustomTokens,
} from "./custom-palette-resolver.ts";
import { PALETTES, type PalettePreset, paletteTokens } from "./palette.ts";

export type {
  CustomTokens,
  LegacyTokenScope,
  Paint,
  PaletteTheme,
  PartialThemeCustomTokens,
  StoredCustomTokens,
  ThemeBaseOverrides,
  ThemeCustomTokens,
};

/**
 * A personal palette (Settings → Appearance → Custom palette): the chosen preset with some of its
 * semantic tokens replaced by colours of the person's own, saved per theme on the account as
 * `appearancePreferences.lightTokens` and `appearancePreferences.darkTokens` (with legacy flat
 * `tokens` still read and scoped by polarity). Only the active resolved theme's customised tokens
 * and derived companion tokens (`--bg-sunken`, `--bg-hover`, `--bg-active`, `--bg-skeleton`,
 * `--text-strong`, `--text-faint`, `--border-strong`, `--accent-soft`) are written onto <html>,
 * leaving untouched themes and workspace custom CSS to cascade normally.
 */

/** One colour the editor offers; `also` are tokens written with the same colour. */
export interface PaletteField {
  readonly token: string;
  readonly label: string;
  readonly hint: string;
  readonly also?: readonly string[];
}

export interface PaletteFieldGroup {
  readonly title: string;
  readonly fields: readonly PaletteField[];
}

/** The tokens that carry the UI, from the server's allow-list (profile_settings.rs). */
export const PALETTE_FIELD_GROUPS: readonly PaletteFieldGroup[] = [
  {
    title: "Surfaces",
    fields: [
      { token: "--bg-app", label: "App frame", hint: "Behind the rail and the panes" },
      { token: "--bg-sidebar", label: "Sidebar", hint: "The conversation list" },
      { token: "--bg-pane", label: "Messages", hint: "The conversation and settings panes" },
      { token: "--bg-raised", label: "Menus and cards", hint: "Menus, dialogs and cards" },
      { token: "--bg-selected", label: "Selected row", hint: "The open conversation" },
    ],
  },
  {
    title: "Text",
    fields: [
      { token: "--text", label: "Primary text", hint: "Messages, names and headings" },
      { token: "--text-muted", label: "Secondary text", hint: "Sidebar names, times and hints" },
    ],
  },
  {
    title: "Accent",
    fields: [
      { token: "--accent-solid", label: "Accent", hint: "Buttons, toggles and badges" },
      { token: "--on-accent", label: "Text on accent", hint: "Labels on accent buttons" },
      { token: "--accent", label: "Links and focus", hint: "Links, focus rings, active icons" },
    ],
  },
  {
    title: "Lines and states",
    fields: [
      { token: "--border", label: "Borders", hint: "Dividers and control outlines" },
      { token: "--mention-bg", label: "Mention highlight", hint: "Messages that mention you" },
      { token: "--mention", label: "Mention marker", hint: "The bar beside a mention" },
      {
        token: "--danger-text",
        label: "Danger",
        hint: "Errors and destructive actions",
        also: ["--danger"],
      },
      {
        token: "--success-text",
        label: "Success",
        hint: "Confirmations and done states",
        also: ["--success"],
      },
    ],
  },
];

export const PALETTE_FIELDS: readonly PaletteField[] = PALETTE_FIELD_GROUPS.flatMap(
  (group) => group.fields,
);

/** Companion semantic tokens derived automatically from custom surfaces, ink, borders and accent. */
export const COMPANION_TOKENS = [
  "--bg-sunken",
  "--bg-hover",
  "--bg-active",
  "--bg-skeleton",
  "--text-strong",
  "--text-faint",
  "--border-strong",
  "--accent-soft",
] as const;

/** Extra tokens painted by `<PalettePreview>` that are not editable fields or derived companions. */
export const PREVIEW_EXTRA_TOKENS = ["--mention-text"] as const;

/** Tokens painted directly by `<PalettePreview>`. */
export const PREVIEW_TOKENS = [
  "--bg-app",
  "--bg-sidebar",
  "--bg-pane",
  "--bg-selected",
  "--border",
  "--text",
  "--text-muted",
  "--accent",
  "--accent-solid",
  "--on-accent",
  "--mention",
  "--mention-bg",
  "--mention-text",
  "--danger-text",
] as const;

/** Driving base tokens sampled from the live page so companion derivation honours workspace CSS. */
export const DERIVATION_BASE_TOKENS = [
  "--bg-app",
  "--bg-sidebar",
  "--bg-pane",
  "--bg-raised",
  "--bg-selected",
  "--bg-sunken",
  "--bg-hover",
  "--bg-active",
  "--text",
  "--text-muted",
  "--border",
  "--accent",
] as const;

/** Every token the palette editor reads from the page (fields, derived companions and preview ink). */
export const EDITOR_TOKENS: readonly string[] = [
  ...PALETTE_FIELDS.map((field) => field.token),
  ...COMPANION_TOKENS,
  ...PREVIEW_EXTRA_TOKENS,
];

/**
 * tokens.css's colour for each semantic token the palette editor or companion derivation touches
 * (light, dark), resolved to its primitive; src/styles/tokens.test.ts keeps them equal to the
 * stylesheet.
 */
export const STYLESHEET_BASE_COLOURS: ReadonlyMap<string, readonly [string, string]> = new Map([
  ["--bg-app", ["oklch(98.5% 0.002 250)", "oklch(17% 0.006 260)"]],
  ["--bg-sidebar", ["oklch(96.5% 0.004 250)", "oklch(20% 0.007 260)"]],
  ["--bg-pane", ["oklch(100% 0 0)", "oklch(23% 0.007 260)"]],
  ["--bg-raised", ["oklch(100% 0 0)", "oklch(27% 0.008 260)"]],
  ["--bg-hover", ["oklch(95% 0.004 250)", "oklch(27% 0.008 260)"]],
  ["--bg-active", ["oklch(92.5% 0.005 250)", "oklch(30% 0.008 260)"]],
  ["--bg-selected", ["oklch(92% 0.02 265)", "oklch(32% 0.03 265)"]],
  ["--bg-sunken", ["oklch(95% 0.004 250)", "oklch(17% 0.006 260)"]],
  ["--bg-skeleton", ["oklch(92.5% 0.005 250)", "oklch(30% 0.008 260)"]],
  ["--text", ["oklch(22% 0.01 260)", "oklch(94% 0.005 260)"]],
  ["--text-strong", ["oklch(22% 0.01 260)", "oklch(100% 0 0)"]],
  ["--text-muted", ["oklch(46% 0.01 260)", "oklch(74% 0.01 260)"]],
  ["--text-faint", ["oklch(51% 0.008 260)", "oklch(69% 0.01 260)"]],
  ["--border", ["oklch(91% 0.004 250)", "oklch(30% 0.008 260)"]],
  ["--border-strong", ["oklch(86% 0.006 255)", "oklch(34% 0.009 260)"]],
  ["--accent", ["oklch(52% 0.19 268)", "oklch(72% 0.14 268)"]],
  ["--accent-solid", ["oklch(52% 0.19 268)", "oklch(56% 0.19 268)"]],
  ["--accent-soft", ["oklch(95% 0.03 268)", "oklch(30% 0.06 268)"]],
  ["--on-accent", ["oklch(100% 0 0)", "oklch(100% 0 0)"]],
  ["--mention", ["oklch(80% 0.13 85)", "oklch(82% 0.12 85)"]],
  ["--mention-bg", ["oklch(97% 0.04 90)", "oklch(82% 0.12 85 / 8%)"]],
  ["--mention-chip-bg", ["oklch(80% 0.13 85 / 35%)", "oklch(82% 0.12 85 / 20%)"]],
  ["--mention-text", ["oklch(48% 0.1 75)", "oklch(84% 0.12 85)"]],
  ["--success", ["oklch(60% 0.15 150)", "oklch(60% 0.15 150)"]],
  ["--success-text", ["oklch(50% 0.13 150)", "oklch(76% 0.15 150)"]],
  ["--warning", ["oklch(75% 0.15 75)", "oklch(75% 0.15 75)"]],
  ["--warning-text", ["oklch(52% 0.12 70)", "oklch(82% 0.13 80)"]],
  ["--danger", ["oklch(53% 0.2 27)", "oklch(72% 0.16 25)"]],
  ["--danger-solid", ["oklch(53% 0.2 27)", "oklch(56% 0.2 27)"]],
  ["--danger-soft", ["oklch(96% 0.025 27)", "oklch(29% 0.06 27)"]],
  ["--danger-text", ["oklch(53% 0.2 27)", "oklch(72% 0.16 25)"]],
  ["--on-danger", ["oklch(100% 0 0)", "oklch(100% 0 0)"]],
]);

/** tokens.css's colour for each token the editor shows (light, dark). */
export const STYLESHEET_COLOURS: ReadonlyMap<string, readonly [string, string]> = new Map(
  PALETTE_FIELDS.flatMap((field): [string, readonly [string, string]][] => {
    const pair = STYLESHEET_BASE_COLOURS.get(field.token);

    return pair === undefined ? [] : [[field.token, pair]];
  }),
);

const PRESET_TABLE: PresetTokenTable = Object.fromEntries(
  PALETTES.flatMap((palette): [string, CustomTokens][] =>
    palette.seed === null
      ? []
      : [[palette.value, Object.fromEntries(paletteTokens(palette.value))]],
  ),
);

const BASE_COLOUR_TABLE: BaseColourTable = Object.fromEntries(STYLESHEET_BASE_COLOURS);

const RESOLVER = createCustomPaletteResolver(PRESET_TABLE, BASE_COLOUR_TABLE);

export const EMPTY_THEME_TOKENS: ThemeCustomTokens = { light: {}, dark: {} };

const WHITE_RGB: Rgb = { r: 255, g: 255, b: 255 };

const VIEWPORT_DARK_RGB: Rgb = { r: 18, g: 18, b: 18 };

/** `#rrggbb` for an sRGB colour. */
export const toHex = RESOLVER.toHex;

/** Parses the hex and `rgb()` forms the server accepts (profile_settings.rs `valid_colour`). */
export const parseColour = RESOLVER.parseColour;

/** The preset's own (light, dark) CSS colour pair for `token`, before any custom colour. */
export function baseTokenPair(
  preset: PalettePreset,
  token: string,
): readonly [string, string] | null {
  return RESOLVER.baseTokenPair(preset, token);
}

/**
 * Infers which theme a legacy flat `tokens` map was authored for, ignoring fully transparent and
 * backdrop-dependent translucent polarity signals so `#0000` surfaces never override opaque ink.
 */
export const legacyTokenScope = RESOLVER.legacyTokenScope;

/** Splits stored account preferences into independent light and dark custom token maps. */
export const resolveAccountCustomTokens = RESOLVER.resolveAccountCustomTokens;

/**
 * Derives unexposed companion tokens (`--bg-sunken`, `--bg-hover`, `--bg-active`, `--bg-skeleton`,
 * `--text-strong`, `--text-faint`, `--border-strong`, `--accent-soft`) for `theme` against the
 * effective ink and surfaces where they paint. Explicitly customised companions are never overwritten.
 */
export function deriveCompanionTokens(
  custom: CustomTokens,
  preset: PalettePreset,
  theme: PaletteTheme,
  baseOverrides?: ReadonlyMap<string, Paint>,
): CustomTokens {
  return RESOLVER.deriveCompanionTokens(custom, preset, theme, baseOverrides);
}

/**
 * Every CSS custom property to write on <html> for the active resolved theme (`activeTheme`).
 * Returns an empty map when `activeTheme` has no custom overrides so the untouched theme's full
 * CSS cascade (including workspace custom CSS and all 61 server-accepted tokens) stays clean.
 */
export function resolvedThemeTokens(
  custom: ThemeCustomTokens,
  preset: PalettePreset,
  activeTheme: PaletteTheme,
  baseOverrides?: ReadonlyMap<string, Paint>,
): ReadonlyMap<string, string> {
  return RESOLVER.resolvedThemeTokens(custom, preset, activeTheme, baseOverrides);
}

/** Effective opaque `#rrggbb` for `--bg-sidebar` in each theme (for `<meta name="theme-color">`). */
export function effectiveSidebarHex(
  custom: ThemeCustomTokens,
  preset: PalettePreset,
  baseOverrides?: ThemeBaseOverrides,
): Readonly<Record<PaletteTheme, string>> {
  return RESOLVER.effectiveSidebarHex(custom, preset, baseOverrides);
}

/**
 * The colour the page computes for `token` in `theme` without any custom colour (the palette over
 * the stylesheet, under workspace CSS), as `getComputedStyle` gives it; null when it can't tell.
 */
export type ColourReader = (token: string, theme: PaletteTheme) => string | null;

const COLOR_FN =
  /^color\(\s*(srgb|srgb-linear|display-p3)\s+([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?)(%?)\s+([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?)(%?)\s+([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?)(%?)(?:\s*\/\s*([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?)(%?))?\s*\)$/i;

function srgbToLinear(channel: number): number {
  const abs = Math.abs(channel);
  const linear = abs <= 0.04045 ? abs / 12.92 : ((abs + 0.055) / 1.055) ** 2.4;

  return channel < 0 ? -linear : linear;
}

function linearToSrgbByte(channel: number): number {
  const c = Math.min(1, Math.max(0, channel));
  const encoded = c <= 0.0031308 ? 12.92 * c : 1.055 * c ** (1 / 2.4) - 0.055;

  return Math.round(encoded * 255);
}

/** A computed colour: hex, `rgb()`, `oklch()`, or CSS Color 4 `color(srgb|srgb-linear|display-p3)`. */
export function parseComputed(value: string): Paint | null {
  const trimmed = value.trim().replace(/\bnone\b/gi, "0");
  const oklch = parseOklch(trimmed);

  if (oklch !== null) return { rgb: oklchToRgb({ ...oklch, alpha: 1 }), alpha: oklch.alpha };

  const match = COLOR_FN.exec(trimmed);

  if (match === null) return parseColour(trimmed);

  const [, spaceRaw = "", rRaw = "0", rPct, gRaw = "0", gPct, bRaw = "0", bPct, aRaw = "1", aPct] =
    match;

  const r = rPct === "%" ? Number(rRaw) / 100 : Number(rRaw);
  const g = gPct === "%" ? Number(gRaw) / 100 : Number(gRaw);
  const b = bPct === "%" ? Number(bRaw) / 100 : Number(bRaw);
  const alphaValue = aPct === "%" ? Number(aRaw) / 100 : Number(aRaw);

  if (![r, g, b, alphaValue].every(Number.isFinite)) return null;

  const alpha = Math.min(1, Math.max(0, alphaValue));
  const space = spaceRaw.toLowerCase();

  if (space === "srgb") {
    const byte = (valueChannel: number) => Math.round(Math.min(1, Math.max(0, valueChannel)) * 255);

    return { rgb: { r: byte(r), g: byte(g), b: byte(b) }, alpha };
  }

  if (space === "srgb-linear") {
    return {
      rgb: { r: linearToSrgbByte(r), g: linearToSrgbByte(g), b: linearToSrgbByte(b) },
      alpha,
    };
  }

  const lr = srgbToLinear(r);
  const lg = srgbToLinear(g);
  const lb = srgbToLinear(b);

  return {
    rgb: {
      r: linearToSrgbByte(1.2249401763 * lr - 0.2249401763 * lg),
      g: linearToSrgbByte(-0.0420569547 * lr + 1.0420569547 * lg),
      b: linearToSrgbByte(-0.0196375546 * lr - 0.0786360456 * lg + 1.0982736001 * lb),
    },
    alpha,
  };
}

/** `#rgb`, `rrggbb` and the like, as typed, to `#rrggbb`; null for anything else. */
export function normalizeHex(input: string): string | null {
  const digits = input.trim().replace(/^#/, "").toLowerCase();

  if (!/^([\da-f]{3}|[\da-f]{6})$/.test(digits)) {
    return null;
  }

  return `#${digits.length === 3 ? [...digits].map((digit) => digit + digit).join("") : digits}`;
}

/**
 * Each editor, companion and preview token's starting paint in `theme`, preserving alpha so
 * translucent surfaces and inks composite over their real painted backdrop later.
 */
export function presetPaints(
  preset: PalettePreset,
  theme: PaletteTheme,
  read?: ColourReader,
): ReadonlyMap<string, Paint> {
  const paint = (token: string): Paint => {
    const computed = read?.(token, theme) ?? null;
    const found = computed === null ? null : parseComputed(computed);

    if (found !== null) return found;

    const pair = baseTokenPair(preset, token);
    const raw = pair === null ? "" : pair[theme === "light" ? 0 : 1];
    const color = parseOklch(raw) ?? { l: 0, c: 0, h: 0, alpha: 1 };

    return { rgb: oklchToRgb({ ...color, alpha: 1 }), alpha: color.alpha };
  };

  return new Map(EDITOR_TOKENS.map((token) => [token, paint(token)]));
}

function accentSolidOnPane(paints: ReadonlyMap<string, Paint>, pane: Rgb): Rgb {
  const accent = paints.get("--accent-solid");

  if (accent === undefined) return pane;

  return accent.alpha < 1 ? composite(accent.rgb, accent.alpha, pane) : accent.rgb;
}

/**
 * The colour every token the editor shows starts from, as `#rrggbb` in `theme`: what `read`
 * finds on the page, else the preset's own. Translucent colours are shown composited over their
 * painted backdrop.
 */
export function presetColours(
  preset: PalettePreset,
  theme: PaletteTheme,
  read?: ColourReader,
): ReadonlyMap<string, string> {
  const paints = effectivePaints({}, presetPaints(preset, theme, read), {}, theme);
  const pane = paints.get("--bg-pane")?.rgb ?? WHITE_RGB;
  const accentSolid = accentSolidOnPane(paints, pane);

  return new Map(
    PALETTE_FIELDS.map((field) => {
      const paint = paints.get(field.token) ?? { rgb: WHITE_RGB, alpha: 1 };
      const backdrop = field.token === "--on-accent" ? accentSolid : pane;

      return [
        field.token,
        toHex(paint.alpha < 1 ? composite(paint.rgb, paint.alpha, backdrop) : paint.rgb),
      ];
    }),
  );
}

const SURFACE_OVER_PANE = new Set([
  "--bg-raised",
  "--bg-sunken",
  "--bg-active",
  "--bg-skeleton",
  "--mention-bg",
  "--accent-soft",
]);

/** Internal keys in `effectivePaints` for `.settings` double-painted over `.app-main`. */
const SETTINGS_PANE_KEY = "settings:--bg-pane";

const SETTINGS_SUNKEN_KEY = "settings:--bg-sunken";

/**
 * Effective paint of every editor, companion and preview token in `theme`:
 * - Surfaces are composited to their actual painted opaque RGB over the real CSS stacking layers
 *   (`body` + `.app-shell` double-paint `--bg-app` over viewport canvas, `.sidebar` and `.app-main`
 *   paint `--bg-sidebar` / `--bg-pane` over `.app-shell`, `.settings` paints `--bg-pane` a second
 *   time over `.app-main`, `--bg-selected` over `--bg-sidebar`, and pane-hosted surfaces over
 *   `--bg-pane`).
 * - `--bg-hover`, `--accent-solid` and foreground tokens keep their own alpha so `contrastReport`
 *   composites them over each real painted backdrop (`--bg-pane`, Settings' double-painted pane
 *   and `--bg-sidebar`, taking the worse ratio).
 */
export function effectivePaints(
  tokens: CustomTokens,
  presets: ReadonlyMap<string, Paint>,
  derived: CustomTokens = {},
  theme: PaletteTheme = "light",
): ReadonlyMap<string, Paint> {
  const merged: CustomTokens = { ...derived, ...tokens };
  const canvas = theme === "light" ? WHITE_RGB : VIEWPORT_DARK_RGB;

  const rawPaint = (token: string): Paint => {
    const value = Object.hasOwn(merged, token) ? merged[token] : undefined;

    return (
      (value === undefined ? null : parseComputed(value)) ??
      presets.get(token) ?? { rgb: canvas, alpha: 1 }
    );
  };

  const paintOver = (token: string, backdrop: Rgb): Rgb => {
    const paint = rawPaint(token);

    return paint.alpha < 1 ? composite(paint.rgb, paint.alpha, backdrop) : paint.rgb;
  };

  // Both `body` (base.css) and `.app-shell` (app-shell.css) paint `background: var(--bg-app)`.
  const bodyApp = paintOver("--bg-app", canvas);
  const app = paintOver("--bg-app", bodyApp);
  const sidebar = paintOver("--bg-sidebar", app);
  const pane = paintOver("--bg-pane", app);
  // Both `.app-main` (app-shell.css) and `.settings` (settings.css) paint `background: var(--bg-pane)`.
  const settingsPane = paintOver("--bg-pane", pane);
  const selected = paintOver("--bg-selected", sidebar);

  const out = new Map<string, Paint>();

  for (const token of EDITOR_TOKENS) {
    if (token === "--bg-app") {
      out.set(token, { rgb: app, alpha: 1 });
    } else if (token === "--bg-sidebar") {
      out.set(token, { rgb: sidebar, alpha: 1 });
    } else if (token === "--bg-pane") {
      out.set(token, { rgb: pane, alpha: 1 });
    } else if (token === "--bg-selected") {
      out.set(token, { rgb: selected, alpha: 1 });
    } else if (SURFACE_OVER_PANE.has(token)) {
      out.set(token, { rgb: paintOver(token, pane), alpha: 1 });
    } else {
      out.set(token, rawPaint(token));
    }
  }

  out.set(SETTINGS_PANE_KEY, { rgb: settingsPane, alpha: 1 });
  out.set(SETTINGS_SUNKEN_KEY, { rgb: paintOver("--bg-sunken", settingsPane), alpha: 1 });

  return out;
}

/**
 * Opaque swatch RGB for each editor and companion token in one theme (for `<input type="color">`
 * pickers and hex inputs).
 */
export function effectiveColours(
  tokens: CustomTokens,
  presets: ReadonlyMap<string, Paint>,
  derived: CustomTokens = {},
  theme: PaletteTheme = "light",
): ReadonlyMap<string, Rgb> {
  const paints = effectivePaints(tokens, presets, derived, theme);
  const pane = paints.get("--bg-pane")?.rgb ?? WHITE_RGB;
  const accentSolid = accentSolidOnPane(paints, pane);

  return new Map(
    EDITOR_TOKENS.map((token) => {
      const paint = paints.get(token) ?? { rgb: pane, alpha: 1 };
      const backdrop = token === "--on-accent" ? accentSolid : pane;

      return [token, paint.alpha < 1 ? composite(paint.rgb, paint.alpha, backdrop) : paint.rgb];
    }),
  );
}

/** The editor, companion and preview paints in each theme (preserving foreground alpha). */
export type ThemePaints = Readonly<Record<PaletteTheme, ReadonlyMap<string, Paint>>>;

/** The opaque swatch colours in each theme. */
export type ThemeColours = Readonly<Record<PaletteTheme, ReadonlyMap<string, Rgb>>>;

/** `tokens` (plus derived companions) over each theme's starting paints. */
export function themePaints(
  tokens: ThemeCustomTokens,
  presets: Readonly<Record<PaletteTheme, ReadonlyMap<string, Paint>>>,
  preset: PalettePreset = "smartfire",
): ThemePaints {
  return {
    light: effectivePaints(
      tokens.light,
      presets.light,
      deriveCompanionTokens(tokens.light, preset, "light", presets.light),
      "light",
    ),
    dark: effectivePaints(
      tokens.dark,
      presets.dark,
      deriveCompanionTokens(tokens.dark, preset, "dark", presets.dark),
      "dark",
    ),
  };
}

/** `tokens` (plus derived companions) as opaque swatch RGBs in each theme. */
export function themeColours(
  tokens: ThemeCustomTokens,
  presets: Readonly<Record<PaletteTheme, ReadonlyMap<string, Paint>>>,
  preset: PalettePreset = "smartfire",
): ThemeColours {
  return {
    light: effectiveColours(
      tokens.light,
      presets.light,
      deriveCompanionTokens(tokens.light, preset, "light", presets.light),
      "light",
    ),
    dark: effectiveColours(
      tokens.dark,
      presets.dark,
      deriveCompanionTokens(tokens.dark, preset, "dark", presets.dark),
      "dark",
    ),
  };
}

function paintToCss({ rgb, alpha }: Paint): string {
  return alpha < 1
    ? `rgb(${rgb.r} ${rgb.g} ${rgb.b} / ${Math.round(alpha * 1000) / 1000})`
    : `rgb(${rgb.r} ${rgb.g} ${rgb.b})`;
}

/**
 * Inline CSS custom properties for `<PalettePreview>` in `theme`, resolved directly from `bases`
 * (including workspace custom CSS), derived companions and `tokens`, so the preview renders the
 * true light or dark theme even in production builds where LightningCSS binds `light-dark()` to
 * `:root`.
 */
export function previewStyleTokens(
  tokens: CustomTokens,
  bases: ReadonlyMap<string, Paint>,
  preset: PalettePreset,
  theme: PaletteTheme,
): Readonly<Record<`--${string}`, string>> {
  const derived = deriveCompanionTokens(tokens, preset, theme, bases);
  const overrides: CustomTokens = { ...derived, ...tokens };

  const style: Record<`--${string}`, string> = {
    "--preview-canvas": theme === "light" ? "#ffffff" : "#121212",
  };

  for (const token of PREVIEW_TOKENS) {
    const custom = Object.hasOwn(overrides, token) ? overrides[token] : undefined;

    if (custom !== undefined) {
      style[token] = custom;
    } else {
      const base = bases.get(token);

      if (base !== undefined) style[token] = paintToCss(base);
    }
  }

  return style;
}

/** A foreground the UI puts on a background, and the WCAG 2 AA ratio it should hold. */
export interface ContrastPair {
  readonly foreground: string;
  readonly background: string;
  /** 4.5:1 for text; 3:1 for large text and UI shapes such as a button against the pane. */
  readonly minimum: 4.5 | 3;
  /** Where "<foreground> on <background>" reads awkwardly. */
  readonly label?: string;
}

export const CONTRAST_PAIRS: readonly ContrastPair[] = [
  { foreground: "--text", background: "--bg-pane", minimum: 4.5 },
  { foreground: "--text", background: "--bg-sidebar", minimum: 4.5 },
  { foreground: "--text", background: "--bg-app", minimum: 4.5 },
  { foreground: "--text", background: "--bg-raised", minimum: 4.5 },
  { foreground: "--text", background: "--bg-selected", minimum: 4.5 },
  {
    foreground: "--text",
    background: "--bg-sunken",
    minimum: 4.5,
    label: "Primary text on cards and inputs",
  },
  {
    foreground: "--text",
    background: "--bg-hover",
    minimum: 4.5,
    label: "Primary text on hovered rows",
  },
  { foreground: "--text", background: "--mention-bg", minimum: 4.5 },
  {
    foreground: "--text-strong",
    background: "--bg-sidebar",
    minimum: 4.5,
    label: "Unread names on sidebar",
  },
  { foreground: "--text-muted", background: "--bg-pane", minimum: 4.5 },
  { foreground: "--text-muted", background: "--bg-sidebar", minimum: 4.5 },
  {
    foreground: "--text-faint",
    background: "--bg-pane",
    minimum: 4.5,
    label: "Faint text on messages",
  },
  { foreground: "--accent", background: "--bg-pane", minimum: 4.5 },
  {
    foreground: "--accent",
    background: "--accent-soft",
    minimum: 4.5,
    label: "Links and focus on soft accent",
  },
  {
    foreground: "--on-accent",
    background: "--accent-solid",
    minimum: 4.5,
    label: "Text on accent buttons",
  },
  { foreground: "--danger-text", background: "--bg-pane", minimum: 4.5 },
  { foreground: "--success-text", background: "--bg-pane", minimum: 4.5 },
  {
    foreground: "--accent-solid",
    background: "--bg-pane",
    minimum: 3,
    label: "Accent buttons against messages",
  },
];

export interface ContrastResult extends ContrastPair {
  readonly label: string;
  readonly ratio: number;
  readonly passes: boolean;
}

const LABELS: ReadonlyMap<string, string> = new Map(
  PALETTE_FIELDS.map((field) => [field.token, field.label]),
);

/**
 * Every pair's WCAG 2 ratio in one theme under `paints` (from `effectivePaints` / `themePaints`),
 * compositing translucent foregrounds over each pair's actual painted background (and checking
 * `--bg-hover` over both `--bg-pane` and `--bg-sidebar` since hovered sidebar rows paint over the
 * sidebar).
 */
export function contrastReport(paints: ReadonlyMap<string, Paint>): readonly ContrastResult[] {
  const pane = paints.get("--bg-pane")?.rgb ?? WHITE_RGB;
  const sidebar = paints.get("--bg-sidebar")?.rgb ?? pane;
  const settingsPane = paints.get(SETTINGS_PANE_KEY)?.rgb ?? pane;
  const settingsSunken = paints.get(SETTINGS_SUNKEN_KEY)?.rgb;

  const ratioAgainst = (fg: Paint, bg: Rgb): number => {
    const paintedFg = fg.alpha < 1 ? composite(fg.rgb, fg.alpha, bg) : fg.rgb;

    return contrastRatio(paintedFg, bg);
  };

  return CONTRAST_PAIRS.map((pair) => {
    const fg = paints.get(pair.foreground) ?? { rgb: WHITE_RGB, alpha: 1 };
    const bgPaint = paints.get(pair.background) ?? { rgb: WHITE_RGB, alpha: 1 };

    const ratio =
      pair.background === "--bg-hover" && bgPaint.alpha < 1
        ? Math.min(
            ratioAgainst(fg, composite(bgPaint.rgb, bgPaint.alpha, pane)),
            ratioAgainst(fg, composite(bgPaint.rgb, bgPaint.alpha, settingsPane)),
            ratioAgainst(fg, composite(bgPaint.rgb, bgPaint.alpha, sidebar)),
          )
        : pair.background === "--accent-solid" && bgPaint.alpha < 1
          ? Math.min(
              ratioAgainst(fg, composite(bgPaint.rgb, bgPaint.alpha, pane)),
              ratioAgainst(fg, composite(bgPaint.rgb, bgPaint.alpha, settingsPane)),
            )
          : pair.background === "--bg-sunken" && settingsSunken !== undefined
            ? Math.min(ratioAgainst(fg, bgPaint.rgb), ratioAgainst(fg, settingsSunken))
            : pair.background === "--bg-pane"
              ? Math.min(ratioAgainst(fg, bgPaint.rgb), ratioAgainst(fg, settingsPane))
              : ratioAgainst(fg, bgPaint.rgb);

    const foreground = LABELS.get(pair.foreground) ?? pair.foreground;
    const background = (LABELS.get(pair.background) ?? pair.background).toLowerCase();

    return {
      ...pair,
      label: pair.label ?? `${foreground} on ${background}`,
      ratio,
      passes: ratio >= pair.minimum,
    };
  });
}

/** A ratio as shown: rounded down, so 4.47:1 never reads as 4.5:1. */
export function formatRatio(ratio: number): string {
  return `${(Math.floor(ratio * 10) / 10).toFixed(1)}:1`;
}

/** `tokens` with `field` (and its companions) set to `colour`. */
export function setFieldColour(
  tokens: CustomTokens,
  field: PaletteField,
  colour: string,
): CustomTokens {
  const written = [field.token, ...(field.also ?? [])].map((token) => [token, colour] as const);

  return { ...tokens, ...Object.fromEntries(written) };
}

/** `tokens` without `field` (and its companions): the preset's colour again. */
export function resetField(tokens: CustomTokens, field: PaletteField): CustomTokens {
  const drop = new Set([field.token, ...(field.also ?? [])]);

  return Object.fromEntries(Object.entries(tokens).filter(([token]) => !drop.has(token)));
}

export function sameTokens(first: CustomTokens, second: CustomTokens): boolean {
  const keys = Object.keys(first);

  return (
    keys.length === Object.keys(second).length && keys.every((key) => first[key] === second[key])
  );
}

export function sameThemeTokens(first: ThemeCustomTokens, second: ThemeCustomTokens): boolean {
  return sameTokens(first.light, second.light) && sameTokens(first.dark, second.dark);
}

/** The token map a save sends: the colours in key order, or `null` to clear them all. */
export function tokensPayload(tokens: CustomTokens): CustomTokens | null {
  const entries = Object.entries(tokens).sort(([first], [second]) => first.localeCompare(second));

  return entries.length === 0 ? null : Object.fromEntries(entries);
}

export interface CustomTokensPatch {
  readonly tokens?: CustomTokens | null;
  readonly lightTokens?: CustomTokens | null;
  readonly darkTokens?: CustomTokens | null;
}

/**
 * Partial appearance patch for saving `drafts` over `saved`: sends ONLY the theme(s) actually
 * edited in this session, so an untouched theme (or a concurrent update from another device) is
 * never overwritten or cleared. Legacy flat `tokens` are migrated atomically on the server.
 */
export function customTokensPatch(
  drafts: PartialThemeCustomTokens,
  saved: ThemeCustomTokens,
): CustomTokensPatch {
  const lightDirty = drafts.light !== undefined && !sameTokens(drafts.light, saved.light);
  const darkDirty = drafts.dark !== undefined && !sameTokens(drafts.dark, saved.dark);

  if (lightDirty && darkDirty) {
    return {
      lightTokens: tokensPayload(drafts.light),
      darkTokens: tokensPayload(drafts.dark),
    };
  }

  if (lightDirty) return { lightTokens: tokensPayload(drafts.light) };

  if (darkDirty) return { darkTokens: tokensPayload(drafts.dark) };

  return {};
}

/** Drops any theme draft from `current` that matches what a completed save sent. */
export function pruneSavedDrafts(
  current: PartialThemeCustomTokens,
  sent: PartialThemeCustomTokens,
): PartialThemeCustomTokens {
  const keepLight = current.light !== undefined && current.light !== sent.light;
  const keepDark = current.dark !== undefined && current.dark !== sent.dark;

  if (keepLight && keepDark) return { light: current.light, dark: current.dark };

  if (keepLight) return { light: current.light };

  if (keepDark) return { dark: current.dark };

  return {};
}
