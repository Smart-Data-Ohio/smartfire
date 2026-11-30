import {
  composite,
  contrastRatio,
  fitGamut,
  type Oklch,
  oklchToRgb,
  parseOklch,
  type Rgb,
  relativeLuminance,
  rgbToOklch,
} from "./color.ts";
import { clampLightness, type PalettePreset, paletteTokens } from "./palette.ts";

/**
 * A personal palette (Settings → Appearance → Custom palette): the chosen preset with some of its
 * semantic tokens replaced by colours of the person's own, saved per theme on the account as
 * `appearancePreferences.lightTokens` and `appearancePreferences.darkTokens` (with legacy flat
 * `tokens` still read and scoped by polarity). Each customised token is written onto <html> as a
 * `light-dark()` pair over the preset's other theme, alongside derived companion tokens
 * (`--bg-sunken`, `--bg-hover`, `--bg-active`, `--bg-skeleton`, `--text-strong`, `--text-faint`,
 * `--border-strong`, `--accent-soft`) so mobile cards, inputs, unread labels and active pills stay
 * legible and matched in every theme.
 */
export type PaletteTheme = "light" | "dark";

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

/** Every token the palette editor reads from the page (editable fields plus derived companions). */
export const EDITOR_TOKENS: readonly string[] = [
  ...PALETTE_FIELDS.map((field) => field.token),
  ...COMPANION_TOKENS,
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

const LIGHT_DARK = /^light-dark\((oklch\([^)]*\)), (oklch\([^)]*\))\)$/;

const BLACK: Oklch = { l: 0, c: 0, h: 0, alpha: 1 };

const WHITE_RGB: Rgb = { r: 255, g: 255, b: 255 };

/** The preset's own (light, dark) CSS colour pair for `token`, before any custom colour. */
export function baseTokenPair(
  preset: PalettePreset,
  token: string,
): readonly [string, string] | null {
  const pair = paletteTokens(preset).get(token);
  const match = pair === undefined ? null : LIGHT_DARK.exec(pair);

  if (match !== null) {
    const [, light = "", dark = ""] = match;

    return [light, dark];
  }

  return STYLESHEET_BASE_COLOURS.get(token) ?? null;
}

/** The preset's own colour for `token` in `theme`, before any custom colour. */
function presetOklch(token: string, preset: PalettePreset, theme: PaletteTheme): Oklch {
  const pair = baseTokenPair(preset, token);
  const raw = pair === null ? "" : pair[theme === "light" ? 0 : 1];

  return parseOklch(raw) ?? BLACK;
}

/** `#rrggbb` for an sRGB colour. */
export function toHex({ r, g, b }: Rgb): string {
  return `#${[r, g, b].map((channel) => channel.toString(16).padStart(2, "0")).join("")}`;
}

/**
 * The colour the page computes for `token` in `theme` without any custom colour (the palette over
 * the stylesheet, under workspace CSS), as `getComputedStyle` gives it; null when it can't tell.
 */
export type ColourReader = (token: string, theme: PaletteTheme) => string | null;

/** A colour with its alpha (1 when opaque). */
export interface Paint {
  readonly rgb: Rgb;
  readonly alpha: number;
}

/**
 * Each editor and companion token's starting paint in `theme`, preserving alpha so translucent
 * tokens (such as dark mode's mention wash) composite over the effective messages pane later.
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

    const color = presetOklch(token, preset, theme);

    return { rgb: oklchToRgb({ ...color, alpha: 1 }), alpha: color.alpha };
  };

  return new Map(EDITOR_TOKENS.map((token) => [token, paint(token)]));
}

/**
 * The colour every token the editor shows starts from, as `#rrggbb` in `theme`: what `read`
 * finds on the page, else the preset's own. A translucent one (the dark theme's mention wash) is
 * shown as painted over the messages pane.
 */
export function presetColours(
  preset: PalettePreset,
  theme: PaletteTheme,
  read?: ColourReader,
): ReadonlyMap<string, string> {
  const paints = presetPaints(preset, theme, read);
  const pane = paints.get("--bg-pane")?.rgb ?? WHITE_RGB;

  return new Map(
    PALETTE_FIELDS.map((field) => {
      const { rgb, alpha } = paints.get(field.token) ?? { rgb: WHITE_RGB, alpha: 1 };

      return [field.token, toHex(alpha < 1 ? composite(rgb, alpha, pane) : rgb)];
    }),
  );
}

const CHANNEL = /^(\d+(?:\.\d+)?|\.\d+)(%?)$/;

function channel(value: string, max: number): number | null {
  const match = CHANNEL.exec(value.trim());

  if (match === null) {
    return null;
  }

  const number = Number(match[1]);
  const scaled = match[2] === "%" ? (number / 100) * max : number;

  return scaled <= max ? scaled : null;
}

/** Parses the hex and `rgb()` forms the server accepts (profile_settings.rs `valid_colour`). */
export function parseColour(value: string): Paint | null {
  const trimmed = value.trim().toLowerCase();
  const hex = /^#([\da-f]{3,4}|[\da-f]{6}|[\da-f]{8})$/.exec(trimmed)?.[1];

  if (hex !== undefined) {
    const long = hex.length <= 4 ? [...hex].map((digit) => digit + digit).join("") : hex;
    const byte = (index: number) => Number.parseInt(long.slice(index * 2, index * 2 + 2), 16);

    return {
      rgb: { r: byte(0), g: byte(1), b: byte(2) },
      alpha: long.length === 8 ? byte(3) / 255 : 1,
    };
  }

  const body = /^rgba?\((.*)\)$/.exec(trimmed)?.[1];

  if (body === undefined) {
    return null;
  }

  const comma = body.includes(",");
  const [rgb = "", alphaPart] = comma ? [body] : body.split("/");
  const alpha = alphaPart === undefined ? [] : [alphaPart];
  const parts = comma ? rgb.split(",") : [...rgb.trim().split(/\s+/), ...alpha];
  const [r, g, b, a] = parts.map((part, index) => channel(part, index < 3 ? 255 : 1));
  const counted = parts.length >= 3 && parts.length <= 4;

  if (!counted || [r, g, b, a].slice(0, parts.length).includes(null)) {
    return null;
  }

  return {
    rgb: { r: Math.round(r ?? 0), g: Math.round(g ?? 0), b: Math.round(b ?? 0) },
    alpha: a ?? 1,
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

const SRGB = /^color\(srgb ([\d.]+) ([\d.]+) ([\d.]+)(?: \/ ([\d.]+))?\)$/;

/** A computed colour: the hex and `rgb()` forms, `oklch()` (Chrome keeps it) or `color(srgb)`. */
function parseComputed(value: string): Paint | null {
  const trimmed = value.trim().replaceAll("none", "0");
  const oklch = parseOklch(trimmed);

  if (oklch !== null) return { rgb: oklchToRgb({ ...oklch, alpha: 1 }), alpha: oklch.alpha };

  const srgb = SRGB.exec(trimmed);

  if (srgb === null) return parseColour(trimmed);

  const [, r = "0", g = "0", b = "0", alpha = "1"] = srgb;

  const byte = (valueChannel: string) =>
    Math.round(Math.min(1, Math.max(0, Number(valueChannel))) * 255);

  return { rgb: { r: byte(r), g: byte(g), b: byte(b) }, alpha: Number(alpha) };
}

/** Custom colours by token name, as `lightTokens`, `darkTokens` or legacy `tokens` hold them. */
export interface CustomTokens {
  readonly [token: string]: string;
}

/** Per-theme custom tokens, independent for light and dark. */
export interface ThemeCustomTokens {
  readonly light: CustomTokens;
  readonly dark: CustomTokens;
}

export const EMPTY_THEME_TOKENS: ThemeCustomTokens = { light: {}, dark: {} };

/** Which theme(s) a legacy flat `tokens` map was built for. */
export type LegacyTokenScope = PaletteTheme | "both";

const LEGACY_SURFACE_TOKENS = [
  "--bg-sidebar",
  "--bg-app",
  "--bg-raised",
  "--bg-selected",
  "--bg-sunken",
  "--bg-hover",
  "--bg-active",
] as const;

const LEGACY_TEXT_TOKENS = ["--text", "--text-strong", "--text-muted"] as const;

/**
 * Infers which theme a legacy flat `tokens` map was authored for:
 * - Light surfaces (luminance >= 0.25) or dark primary ink (luminance < 0.18) scope to `light`.
 * - Dark surfaces (luminance < 0.25) or light primary ink (luminance >= 0.35) scope to `dark`.
 * - Pure accent / border / mention overrides with no surface or ink polarity signal apply to both.
 */
export function legacyTokenScope(tokens: CustomTokens): LegacyTokenScope {
  const pane = tokens["--bg-pane"];
  const panePaint = pane === undefined ? null : parseColour(pane);

  if (panePaint !== null) {
    return relativeLuminance(panePaint.rgb) >= 0.25 ? "light" : "dark";
  }

  const surfaces: number[] = [];

  for (const name of LEGACY_SURFACE_TOKENS) {
    const raw = tokens[name];
    const parsed = raw === undefined ? null : parseColour(raw);

    if (parsed !== null) surfaces.push(relativeLuminance(parsed.rgb));
  }

  if (surfaces.length > 0) {
    const average = surfaces.reduce((sum, value) => sum + value, 0) / surfaces.length;

    return average >= 0.25 ? "light" : "dark";
  }

  for (const name of LEGACY_TEXT_TOKENS) {
    const raw = tokens[name];
    const parsed = raw === undefined ? null : parseColour(raw);

    if (parsed === null) continue;

    const lum = relativeLuminance(parsed.rgb);

    if (lum < 0.18) return "light";

    if (lum >= 0.35) return "dark";
  }

  return "both";
}

export interface StoredCustomTokens {
  readonly tokens?: CustomTokens;
  readonly lightTokens?: CustomTokens;
  readonly darkTokens?: CustomTokens;
}

/** Splits stored account preferences into independent light and dark custom token maps. */
export function resolveAccountCustomTokens(
  account: StoredCustomTokens | null | undefined,
): ThemeCustomTokens {
  if (account === null || account === undefined) return EMPTY_THEME_TOKENS;

  const legacy = account.tokens;
  let legacyLight: CustomTokens = {};
  let legacyDark: CustomTokens = {};

  if (legacy !== undefined && Object.keys(legacy).length > 0) {
    const scope = legacyTokenScope(legacy);

    if (scope === "light" || scope === "both") legacyLight = legacy;

    if (scope === "dark" || scope === "both") legacyDark = legacy;
  }

  return {
    light: { ...legacyLight, ...account.lightTokens },
    dark: { ...legacyDark, ...account.darkTokens },
  };
}

function settle(color: Oklch): Oklch {
  const l = Math.min(1, Math.max(0, Math.round(color.l * 1000) / 1000));
  const h = Math.round(color.h) % 360;
  const fitted = fitGamut({ l, c: Math.max(0, color.c), h, alpha: 1 });

  return { l, c: Math.floor(fitted.c * 1000) / 1000, h, alpha: 1 };
}

function formatOklch(color: Oklch): string {
  return `oklch(${(color.l * 100).toFixed(1)}% ${color.c.toFixed(3)} ${color.h})`;
}

function weakest(color: Oklch, backgrounds: readonly Oklch[]): number {
  const ink = oklchToRgb(color);

  return Math.min(...backgrounds.map((background) => contrastRatio(ink, oklchToRgb(background))));
}

function hasAny(tokens: CustomTokens, names: readonly string[]): boolean {
  return names.some((name) => tokens[name] !== undefined);
}

const TARGET_CONTRAST = 4.55;

const CORE_SURFACES = ["--bg-pane", "--bg-sidebar", "--bg-app"] as const;

const ALL_EDITABLE_SURFACES = [
  "--bg-app",
  "--bg-sidebar",
  "--bg-pane",
  "--bg-raised",
  "--bg-selected",
] as const;

/**
 * Derives unexposed companion tokens (`--bg-sunken`, `--bg-hover`, `--bg-active`, `--bg-skeleton`,
 * `--text-strong`, `--text-faint`, `--border-strong`, `--accent-soft`) for `theme` whenever their
 * driving tokens are customised, keeping mobile cards, inputs, hover states, unread labels and
 * active pills harmonized and legible. Explicitly customised companions are never overwritten.
 */
export function deriveCompanionTokens(
  custom: CustomTokens,
  preset: PalettePreset,
  theme: PaletteTheme,
): CustomTokens {
  if (Object.keys(custom).length === 0) return {};

  const effectiveOklch = (token: string): Oklch => {
    const raw = custom[token];
    const parsed = raw === undefined ? null : parseColour(raw);

    return parsed !== null
      ? rgbToOklch(parsed.rgb, parsed.alpha)
      : presetOklch(token, preset, theme);
  };

  const pane = effectiveOklch("--bg-pane");
  const lightSurface = pane.l >= 0.5;
  const surfaceCustom = hasAny(custom, CORE_SURFACES);
  const anySurfaceCustom = hasAny(custom, ALL_EDITABLE_SURFACES);
  const derived: Record<string, string> = {};

  let sunken = presetOklch("--bg-sunken", preset, theme);
  let hover = presetOklch("--bg-hover", preset, theme);
  let active = presetOklch("--bg-active", preset, theme);

  if (surfaceCustom) {
    const sidebar = effectiveOklch("--bg-sidebar");
    const app = effectiveOklch("--bg-app");
    const tintSource = pane.c >= 0.002 ? pane : sidebar.c >= 0.002 ? sidebar : app;
    const tintC = Math.min(tintSource.c, 0.025);
    const tintH = tintSource.h;

    const sunkenL = lightSurface
      ? Math.max(0.84, Math.min(0.96, pane.l - 0.045))
      : pane.l < 0.16
        ? Math.max(0.16, pane.l + 0.06)
        : Math.max(0.12, pane.l - 0.06);

    const hoverL = lightSurface
      ? Math.max(0.82, pane.l - 0.06)
      : Math.min(0.45, Math.max(0.2, pane.l + 0.04));

    const activeL = lightSurface
      ? Math.max(0.79, pane.l - 0.085)
      : Math.min(0.48, Math.max(0.24, pane.l + 0.07));

    sunken = settle({ l: sunkenL, c: tintC, h: tintH, alpha: 1 });
    hover = settle({ l: hoverL, c: tintC, h: tintH, alpha: 1 });
    active = settle({ l: activeL, c: tintC, h: tintH, alpha: 1 });

    const setIfUncustomised = (name: string, value: Oklch) => {
      if (custom[name] === undefined) derived[name] = formatOklch(value);
    };

    setIfUncustomised("--bg-sunken", sunken);
    setIfUncustomised("--bg-hover", hover);
    setIfUncustomised("--bg-active", active);
    setIfUncustomised("--bg-skeleton", active);
  } else {
    sunken = effectiveOklch("--bg-sunken");
    hover = effectiveOklch("--bg-hover");
    active = effectiveOklch("--bg-active");
  }

  const surfaces: readonly Oklch[] = [
    ...ALL_EDITABLE_SURFACES.map((token) => effectiveOklch(token)),
    sunken,
    hover,
    active,
  ];

  const direction = lightSurface ? "darker" : "lighter";

  if (
    (custom["--text"] !== undefined || anySurfaceCustom) &&
    custom["--text-strong"] === undefined
  ) {
    const text = effectiveOklch("--text");

    const candidate: Oklch = lightSurface
      ? { l: Math.max(0, text.l - 0.04), c: text.c, h: text.h, alpha: 1 }
      : { l: Math.min(1, text.l + 0.06), c: text.c * 0.5, h: text.h, alpha: 1 };

    derived["--text-strong"] = formatOklch(clampLightness(candidate, surfaces, direction));
  }

  if (
    (custom["--text-muted"] !== undefined || anySurfaceCustom) &&
    custom["--text-faint"] === undefined
  ) {
    const muted = effectiveOklch("--text-muted");

    const candidate: Oklch = lightSurface
      ? { l: Math.min(0.65, muted.l + 0.05), c: muted.c, h: muted.h, alpha: 1 }
      : { l: Math.max(0.45, muted.l - 0.05), c: muted.c, h: muted.h, alpha: 1 };

    const faint =
      weakest(muted, surfaces) >= TARGET_CONTRAST
        ? clampLightness(candidate, surfaces, direction)
        : settle(muted);

    derived["--text-faint"] = formatOklch(faint);
  }

  if (
    (custom["--border"] !== undefined || surfaceCustom) &&
    custom["--border-strong"] === undefined
  ) {
    const border = effectiveOklch("--border");

    const strongL = lightSurface
      ? Math.max(0.15, border.l - 0.05)
      : Math.min(0.85, border.l + 0.04);

    derived["--border-strong"] = formatOklch(
      settle({ l: strongL, c: border.c, h: border.h, alpha: 1 }),
    );
  }

  if (
    hasAny(custom, ["--accent", "--accent-solid", "--bg-pane"]) &&
    custom["--accent-soft"] === undefined
  ) {
    const accent =
      custom["--accent"] !== undefined
        ? effectiveOklch("--accent")
        : custom["--accent-solid"] !== undefined
          ? effectiveOklch("--accent-solid")
          : effectiveOklch("--accent");

    const link = effectiveOklch("--accent");
    const linkRgb = oklchToRgb(link);

    let soft = settle({
      l: lightSurface
        ? Math.min(0.96, Math.max(0.88, pane.l - 0.045))
        : Math.min(0.36, Math.max(0.24, pane.l + 0.07)),
      c: lightSurface ? Math.min(0.04, accent.c * 0.25) : Math.min(0.07, accent.c * 0.45),
      h: accent.h,
      alpha: 1,
    });

    const step = lightSurface ? 0.005 : -0.005;

    while (contrastRatio(linkRgb, oklchToRgb(soft)) < TARGET_CONTRAST) {
      const nextL = soft.l + step;

      if (lightSurface ? nextL > 0.985 : nextL < 0.16) break;
      soft = settle({ ...soft, l: nextL });
    }

    derived["--accent-soft"] = formatOklch(soft);
  }

  return derived;
}

/**
 * Every CSS custom property to write on <html> for `custom` over `preset`, as `light-dark()` pairs
 * whenever light and dark differ, so customising one theme never bleeds into the other.
 */
export function resolvedRootTokens(
  custom: ThemeCustomTokens,
  preset: PalettePreset,
): ReadonlyMap<string, string> {
  const lightTokens: CustomTokens = {
    ...deriveCompanionTokens(custom.light, preset, "light"),
    ...custom.light,
  };

  const darkTokens: CustomTokens = {
    ...deriveCompanionTokens(custom.dark, preset, "dark"),
    ...custom.dark,
  };

  const names = new Set([...Object.keys(lightTokens), ...Object.keys(darkTokens)]);
  const entries = new Map<string, string>();

  for (const name of names) {
    const base = baseTokenPair(preset, name);
    const light = lightTokens[name] ?? base?.[0];
    const dark = darkTokens[name] ?? base?.[1];

    if (light !== undefined && dark !== undefined) {
      entries.set(name, light === dark ? light : `light-dark(${light}, ${dark})`);
    } else if (light !== undefined) {
      entries.set(name, light);
    } else if (dark !== undefined) {
      entries.set(name, dark);
    }
  }

  return entries;
}

/** Effective `#rrggbb` for `--bg-sidebar` in each theme (for `<meta name="theme-color">`). */
export function effectiveSidebarHex(
  custom: ThemeCustomTokens,
  preset: PalettePreset,
): Readonly<Record<PaletteTheme, string>> {
  const resolveTheme = (theme: PaletteTheme): string => {
    const override = custom[theme]["--bg-sidebar"];
    const parsed = override === undefined ? null : parseColour(override);

    if (parsed !== null) return toHex(parsed.rgb);

    return toHex(oklchToRgb(presetOklch("--bg-sidebar", preset, theme)));
  };

  return { light: resolveTheme("light"), dark: resolveTheme("dark") };
}

/**
 * The colour each editor and companion token paints with in one theme: explicit custom overrides,
 * then derived companions, else the preset's paint, with translucent values composited over the
 * effective messages pane.
 */
export function effectiveColours(
  tokens: CustomTokens,
  presets: ReadonlyMap<string, Paint>,
  derived: CustomTokens = {},
): ReadonlyMap<string, Rgb> {
  const merged: CustomTokens = { ...derived, ...tokens };
  const fallback = presets.get("--bg-pane")?.rgb ?? WHITE_RGB;

  const paint = (token: string): Paint | null => {
    const value = merged[token];

    return (value === undefined ? null : parseComputed(value)) ?? presets.get(token) ?? null;
  };

  const pane = paint("--bg-pane")?.rgb ?? fallback;

  return new Map(
    EDITOR_TOKENS.map((token) => {
      const color = paint(token) ?? { rgb: fallback, alpha: 1 };

      return [token, color.alpha < 1 ? composite(color.rgb, color.alpha, pane) : color.rgb];
    }),
  );
}

/** The editor and companion colours in each theme. */
export type ThemeColours = Readonly<Record<PaletteTheme, ReadonlyMap<string, Rgb>>>;

/** `tokens` (plus derived companions) over each theme's starting paints. */
export function themeColours(
  tokens: ThemeCustomTokens,
  presets: Readonly<Record<PaletteTheme, ReadonlyMap<string, Paint>>>,
  preset: PalettePreset = "smartfire",
): ThemeColours {
  return {
    light: effectiveColours(
      tokens.light,
      presets.light,
      deriveCompanionTokens(tokens.light, preset, "light"),
    ),
    dark: effectiveColours(
      tokens.dark,
      presets.dark,
      deriveCompanionTokens(tokens.dark, preset, "dark"),
    ),
  };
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

/** Every pair's WCAG 2 ratio in one theme under `colours` (from `effectiveColours` / `themeColours`). */
export function contrastReport(colours: ReadonlyMap<string, Rgb>): readonly ContrastResult[] {
  return CONTRAST_PAIRS.map((pair) => {
    const ratio = contrastRatio(
      colours.get(pair.foreground) ?? WHITE_RGB,
      colours.get(pair.background) ?? WHITE_RGB,
    );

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
 * Partial appearance patch for saving `next` over `saved`: sends only the theme(s) that changed,
 * and clears legacy flat `tokens` when migrating an account off it.
 */
export function customTokensPatch(
  next: ThemeCustomTokens,
  saved: ThemeCustomTokens,
  hasLegacyTokens: boolean,
): CustomTokensPatch {
  if (hasLegacyTokens) {
    return {
      tokens: null,
      lightTokens: tokensPayload(next.light),
      darkTokens: tokensPayload(next.dark),
    };
  }

  const lightChanged = !sameTokens(next.light, saved.light);
  const darkChanged = !sameTokens(next.dark, saved.dark);

  if (lightChanged && darkChanged) {
    return {
      lightTokens: tokensPayload(next.light),
      darkTokens: tokensPayload(next.dark),
    };
  }

  if (lightChanged) return { lightTokens: tokensPayload(next.light) };

  if (darkChanged) return { darkTokens: tokensPayload(next.dark) };

  return {};
}
