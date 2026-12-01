import type { Oklch, Rgb } from "./color.ts";

/**
 * Pure custom-palette colour resolver shared identically by the SPA (`custom-palette.ts` /
 * `appearance.ts`) and `index.html`'s pre-paint blocking script (`palette-table.ts` inlines
 * `createCustomPaletteResolver.toString()`). Keeping zero external runtime imports inside the
 * factory guarantees both boot and hydration run the exact same algorithm and emit identical
 * tokens.
 */
export type PaletteTheme = "light" | "dark";

/** Which theme(s) a legacy flat `tokens` map was built for. */
export type LegacyTokenScope = PaletteTheme | "both";

/** A colour with its alpha (1 when opaque). */
export interface Paint {
  readonly rgb: Rgb;
  readonly alpha: number;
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

/** Per-theme edits in progress: omitted themes follow the account's latest snapshot. */
export interface PartialThemeCustomTokens {
  readonly light?: CustomTokens;
  readonly dark?: CustomTokens;
}

export interface StoredCustomTokens {
  readonly tokens?: CustomTokens;
  readonly lightTokens?: CustomTokens;
  readonly darkTokens?: CustomTokens;
}

export interface PresetTokenTable {
  readonly [preset: string]: CustomTokens;
}

export interface BaseColourTable {
  readonly [token: string]: readonly [string, string];
}

export interface ThemeBaseOverrides {
  readonly light?: ReadonlyMap<string, Paint>;
  readonly dark?: ReadonlyMap<string, Paint>;
}

export interface CustomPaletteResolver {
  readonly parseColour: (value: string) => Paint | null;
  readonly toHex: (color: Rgb) => string;
  readonly baseTokenPair: (preset: string, token: string) => readonly [string, string] | null;
  readonly legacyTokenScope: (tokens: CustomTokens) => LegacyTokenScope;
  readonly resolveAccountCustomTokens: (
    account: StoredCustomTokens | null | undefined,
  ) => ThemeCustomTokens;
  readonly deriveCompanionTokens: (
    custom: CustomTokens,
    preset: string,
    theme: PaletteTheme,
    baseOverrides?: ReadonlyMap<string, Paint>,
  ) => CustomTokens;
  readonly resolvedThemeTokens: (
    custom: ThemeCustomTokens,
    preset: string,
    activeTheme: PaletteTheme,
    baseOverrides?: ReadonlyMap<string, Paint>,
  ) => ReadonlyMap<string, string>;
  readonly effectiveSidebarHex: (
    custom: ThemeCustomTokens,
    preset: string,
    baseOverrides?: ThemeBaseOverrides,
  ) => Readonly<Record<PaletteTheme, string>>;
}

/**
 * Self-contained factory (no external closures) so `palette-table.ts` can inline its runtime code
 * directly into `index.html`'s blocking script alongside the preset and base-colour tables.
 */
export function createCustomPaletteResolver(
  presets: PresetTokenTable,
  baseColours: BaseColourTable,
): CustomPaletteResolver {
  const OKLCH_RE =
    /^oklch\(\s*([\d.]+)(%?)\s+([\d.]+)\s+([\d.]+)(?:deg)?\s*(?:\/\s*([\d.]+)(%?))?\s*\)$/;

  const LIGHT_DARK_RE = /^light-dark\((oklch\([^)]*\)), (oklch\([^)]*\))\)$/;
  const CHANNEL_RE = /^([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?)(%?)$/;
  const BLACK_OKLCH: Oklch = { l: 0, c: 0, h: 0, alpha: 1 };
  const BLACK_RGB: Rgb = { r: 0, g: 0, b: 0 };
  const WHITE_RGB: Rgb = { r: 255, g: 255, b: 255 };
  const DARK_PANE_RGB: Rgb = { r: 29, g: 31, b: 36 };
  const VIEWPORT_DARK_RGB: Rgb = { r: 18, g: 18, b: 18 };
  const TARGET_CONTRAST = 4.55;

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
  const CORE_SURFACES = ["--bg-pane", "--bg-sidebar", "--bg-app"] as const;

  const ALL_EDITABLE_SURFACES = [
    "--bg-app",
    "--bg-sidebar",
    "--bg-pane",
    "--bg-raised",
    "--bg-selected",
  ] as const;

  const clamp01 = (value: number): number => Math.min(1, Math.max(0, value));

  const parseOklch = (value: string): Oklch | null => {
    const match = OKLCH_RE.exec(value.trim());

    if (match === null) return null;

    const [, lRaw = "0", lPercent, cRaw = "0", hRaw = "0", aRaw, aPercent] = match;
    const l = lPercent === "%" ? Number(lRaw) / 100 : Number(lRaw);
    const alphaRaw = aRaw === undefined ? 1 : Number(aRaw);
    const alpha = aPercent === "%" ? alphaRaw / 100 : alphaRaw;

    return { l, c: Number(cRaw), h: Number(hRaw), alpha };
  };

  const oklchToLinearSrgb = (color: Oklch): Rgb => {
    const hue = (color.h * Math.PI) / 180;
    const a = color.c * Math.cos(hue);
    const b = color.c * Math.sin(hue);
    const l1 = color.l + 0.3963377774 * a + 0.2158037573 * b;
    const m1 = color.l - 0.1055613458 * a - 0.0638541728 * b;
    const s1 = color.l - 0.0894841775 * a - 1.291485548 * b;
    const l3 = l1 ** 3;
    const m3 = m1 ** 3;
    const s3 = s1 ** 3;

    return {
      r: 4.0767416621 * l3 - 3.3077115913 * m3 + 0.2309699292 * s3,
      g: -1.2684380046 * l3 + 2.6097574011 * m3 - 0.3413193965 * s3,
      b: -0.0041960863 * l3 - 0.7034186147 * m3 + 1.707614701 * s3,
    };
  };

  const gammaEncode = (channel: number): number => {
    const c = clamp01(channel);

    return c <= 0.0031308 ? 12.92 * c : 1.055 * c ** (1 / 2.4) - 0.055;
  };

  const inGamut = (color: Oklch): boolean => {
    const linear = oklchToLinearSrgb(color);

    return [linear.r, linear.g, linear.b].every(
      (channel) => channel >= -1e-4 && channel <= 1 + 1e-4,
    );
  };

  const fitGamut = (color: Oklch): Oklch => {
    if (inGamut(color)) return color;

    let low = 0;
    let high = color.c;

    for (let step = 0; step < 20; step += 1) {
      const middle = (low + high) / 2;

      if (inGamut({ ...color, c: middle })) low = middle;
      else high = middle;
    }

    return { ...color, c: low };
  };

  const oklchToRgb = (color: Oklch): Rgb => {
    const linear = oklchToLinearSrgb(color);

    return {
      r: Math.round(gammaEncode(linear.r) * 255),
      g: Math.round(gammaEncode(linear.g) * 255),
      b: Math.round(gammaEncode(linear.b) * 255),
    };
  };

  const linearize = (channel255: number): number => {
    const c = channel255 / 255;

    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  };

  const rgbToOklch = (color: Rgb, alpha = 1): Oklch => {
    const r = linearize(color.r);
    const g = linearize(color.g);
    const b = linearize(color.b);
    const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
    const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
    const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
    const lightness = 0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s;
    const a = 1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s;
    const bAxis = 0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s;
    const chroma = Math.hypot(a, bAxis);
    const rawHue = chroma < 1e-6 ? 0 : (Math.atan2(bAxis, a) * 180) / Math.PI;
    const hue = rawHue < 0 ? rawHue + 360 : rawHue;

    return { l: clamp01(lightness), c: chroma, h: hue, alpha };
  };

  const relativeLuminance = (color: Rgb): number =>
    0.2126 * linearize(color.r) + 0.7152 * linearize(color.g) + 0.0722 * linearize(color.b);

  const composite = (foreground: Rgb, alpha: number, background: Rgb): Rgb => {
    const mix = (front: number, back: number) => Math.round(front * alpha + back * (1 - alpha));

    return {
      r: mix(foreground.r, background.r),
      g: mix(foreground.g, background.g),
      b: mix(foreground.b, background.b),
    };
  };

  const contrastRatio = (first: Rgb, second: Rgb): number => {
    const a = relativeLuminance(first);
    const b = relativeLuminance(second);
    const [light, dark] = a > b ? [a, b] : [b, a];

    return (light + 0.05) / (dark + 0.05);
  };

  const paintContrast = (foreground: Paint, background: Rgb): number => {
    const painted =
      foreground.alpha < 1
        ? composite(foreground.rgb, foreground.alpha, background)
        : foreground.rgb;

    return contrastRatio(painted, background);
  };

  const toHex = ({ r, g, b }: Rgb): string =>
    `#${[r, g, b].map((channel) => channel.toString(16).padStart(2, "0")).join("")}`;

  const parseChannel = (value: string, max: number): number | null => {
    const match = CHANNEL_RE.exec(value.trim());

    if (match === null) return null;

    const number = Number(match[1]);
    const limit = match[2] === "%" ? 100 : max;

    if (!Number.isFinite(number) || number < 0 || number > limit) return null;

    return match[2] === "%" ? (number * max) / 100 : number;
  };

  const parseColour = (value: string): Paint | null => {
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

    const body = /^rgba?\(([\s\S]*)\)$/.exec(trimmed)?.[1];

    if (body === undefined) return null;

    const isRgba = trimmed.startsWith("rgba(");
    const comma = body.includes(",");
    let parts: readonly string[];

    if (comma) {
      if (body.includes("/")) return null;

      parts = body.split(",").map((part) => part.trim());

      if (parts.length < 3 || parts.length > 4 || (isRgba && parts.length !== 4)) return null;
    } else {
      const slashParts = body.split("/");

      if (slashParts.length > 2) return null;

      const rgbPart = (slashParts[0] ?? "").replace(/^[ \t\n\r\f]+|[ \t\n\r\f]+$/g, "");

      if (rgbPart === "") return null;

      const rgbParts = rgbPart.split(/[ \t\n\r\f]+/);

      if (rgbParts.length !== 3) return null;

      parts = slashParts.length === 2 ? [...rgbParts, (slashParts[1] ?? "").trim()] : rgbParts;
    }

    const [r, g, b, a] = parts.map((part, index) => parseChannel(part, index < 3 ? 255 : 1));

    if ([r, g, b, a].slice(0, parts.length).includes(null)) return null;

    const clampByte = (channel: number) => Math.min(255, Math.max(0, Math.round(channel)));

    return {
      rgb: { r: clampByte(r ?? 0), g: clampByte(g ?? 0), b: clampByte(b ?? 0) },
      alpha: clamp01(a ?? 1),
    };
  };

  const baseTokenPair = (preset: string, token: string): readonly [string, string] | null => {
    const presetMap = Object.hasOwn(presets, preset) ? presets[preset] : undefined;

    const pair =
      presetMap !== undefined && Object.hasOwn(presetMap, token) ? presetMap[token] : undefined;

    const match = pair === undefined ? null : LIGHT_DARK_RE.exec(pair);

    if (match !== null) {
      const [, light = "", dark = ""] = match;

      return [light, dark];
    }

    return Object.hasOwn(baseColours, token) ? (baseColours[token] ?? null) : null;
  };

  const presetOklch = (token: string, preset: string, theme: PaletteTheme): Oklch => {
    const pair = baseTokenPair(preset, token);
    const raw = pair === null ? "" : pair[theme === "light" ? 0 : 1];

    return parseOklch(raw) ?? BLACK_OKLCH;
  };

  const presetPaint = (token: string, preset: string, theme: PaletteTheme): Paint => {
    const color = presetOklch(token, preset, theme);

    return { rgb: oklchToRgb({ ...color, alpha: 1 }), alpha: color.alpha };
  };

  const settle = (color: Oklch): Oklch => {
    const l = Math.min(1, Math.max(0, Math.round(color.l * 1000) / 1000));
    const h = Math.round(color.h) % 360;
    const fitted = fitGamut({ l, c: Math.max(0, color.c), h, alpha: 1 });

    return { l, c: Math.floor(fitted.c * 1000) / 1000, h, alpha: 1 };
  };

  const formatOklch = (color: Oklch): string =>
    `oklch(${(color.l * 100).toFixed(1)}% ${color.c.toFixed(3)} ${color.h})`;

  const weakest = (color: Oklch, backgrounds: readonly Oklch[]): number => {
    const ink = oklchToRgb(color);

    return Math.min(...backgrounds.map((background) => contrastRatio(ink, oklchToRgb(background))));
  };

  const clampLightness = (
    color: Oklch,
    backgrounds: readonly Oklch[],
    direction: "darker" | "lighter",
  ): Oklch => {
    const step = direction === "darker" ? -0.005 : 0.005;
    let candidate = settle(color);

    while (weakest(candidate, backgrounds) < TARGET_CONTRAST) {
      const nextL = candidate.l + step;

      if (nextL < 0 || nextL > 1) break;
      candidate = settle({ ...candidate, l: nextL });
    }

    return candidate;
  };

  const clampSurface = (color: Oklch, ink: Paint, direction: "darker" | "lighter"): Oklch => {
    const step = direction === "darker" ? -0.005 : 0.005;
    let candidate = settle(color);

    while (paintContrast(ink, oklchToRgb(candidate)) < TARGET_CONTRAST) {
      const nextL = candidate.l + step;

      if (nextL < 0 || nextL > 1) break;
      candidate = settle({ ...candidate, l: nextL });
    }

    return candidate;
  };

  const hasAny = (tokens: CustomTokens, names: readonly string[]): boolean =>
    names.some((name) => Object.hasOwn(tokens, name) && tokens[name] !== undefined);

  const surfaceLuminanceSignal = (paint: Paint): number | null => {
    if (paint.alpha === 0) return null;

    const onLight = relativeLuminance(composite(paint.rgb, paint.alpha, WHITE_RGB));
    const onDark = relativeLuminance(composite(paint.rgb, paint.alpha, DARK_PANE_RGB));

    if (onLight >= 0.25 && onDark >= 0.25) return (onLight + onDark) / 2;

    if (onLight < 0.25 && onDark < 0.25) return (onLight + onDark) / 2;

    return null;
  };

  const legacyTokenScope = (tokens: CustomTokens): LegacyTokenScope => {
    const pane = Object.hasOwn(tokens, "--bg-pane") ? tokens["--bg-pane"] : undefined;
    const panePaint = pane === undefined ? null : parseColour(pane);
    const paneSignal = panePaint === null ? null : surfaceLuminanceSignal(panePaint);

    if (paneSignal !== null) return paneSignal >= 0.25 ? "light" : "dark";

    const surfaces: number[] = [];

    for (const name of LEGACY_SURFACE_TOKENS) {
      const raw = Object.hasOwn(tokens, name) ? tokens[name] : undefined;
      const parsed = raw === undefined ? null : parseColour(raw);
      const signal = parsed === null ? null : surfaceLuminanceSignal(parsed);

      if (signal !== null) surfaces.push(signal);
    }

    if (surfaces.length > 0) {
      const average = surfaces.reduce((sum, value) => sum + value, 0) / surfaces.length;

      return average >= 0.25 ? "light" : "dark";
    }

    for (const name of LEGACY_TEXT_TOKENS) {
      const raw = Object.hasOwn(tokens, name) ? tokens[name] : undefined;
      const parsed = raw === undefined ? null : parseColour(raw);

      if (parsed === null || parsed.alpha === 0) continue;

      const onLight = relativeLuminance(composite(parsed.rgb, parsed.alpha, WHITE_RGB));
      const onDark = relativeLuminance(composite(parsed.rgb, parsed.alpha, DARK_PANE_RGB));

      if (onLight < 0.18 && onDark < 0.18) return "light";

      if (onLight >= 0.35 && onDark >= 0.35) return "dark";
    }

    return "both";
  };

  const resolveAccountCustomTokens = (
    account: StoredCustomTokens | null | undefined,
  ): ThemeCustomTokens => {
    if (account === null || account === undefined) return { light: {}, dark: {} };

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
  };

  const deriveCompanionTokens = (
    custom: CustomTokens,
    preset: string,
    theme: PaletteTheme,
    baseOverrides?: ReadonlyMap<string, Paint>,
  ): CustomTokens => {
    if (Object.keys(custom).length === 0) return {};

    const canvas = theme === "light" ? WHITE_RGB : VIEWPORT_DARK_RGB;

    const basePaintOf = (token: string): Paint =>
      baseOverrides?.get(token) ?? presetPaint(token, preset, theme);

    const paintOf = (token: string): Paint => {
      const raw = Object.hasOwn(custom, token) ? custom[token] : undefined;
      const parsed = raw === undefined ? null : parseColour(raw);

      return parsed ?? basePaintOf(token);
    };

    const paintedOver = (token: string, backdrop: Rgb): Rgb => {
      const paint = paintOf(token);

      return paint.alpha < 1 ? composite(paint.rgb, paint.alpha, backdrop) : paint.rgb;
    };

    // Both `body` and `.app-shell` paint `--bg-app` over the viewport canvas.
    const bodyAppRgb = paintedOver("--bg-app", canvas);
    const appRgb = paintedOver("--bg-app", bodyAppRgb);
    const sidebarRgb = paintedOver("--bg-sidebar", appRgb);
    const paneRgb = paintedOver("--bg-pane", appRgb);
    const raisedRgb = paintedOver("--bg-raised", paneRgb);
    const selectedRgb = paintedOver("--bg-selected", sidebarRgb);

    const app = rgbToOklch(appRgb);
    const sidebar = rgbToOklch(sidebarRgb);
    const pane = rgbToOklch(paneRgb);
    const raised = rgbToOklch(raisedRgb);
    const selected = rgbToOklch(selectedRgb);

    const textPaint = paintOf("--text");
    const inkPaint = textPaint.alpha > 0 ? textPaint : basePaintOf("--text");
    const darkInk = paintContrast(inkPaint, WHITE_RGB) >= paintContrast(inkPaint, BLACK_RGB);
    const textOklch = rgbToOklch(inkPaint.rgb);
    const surfaceCustom = hasAny(custom, CORE_SURFACES);
    const anySurfaceCustom = hasAny(custom, ALL_EDITABLE_SURFACES);
    const derived: Record<string, string> = {};

    let sunken = rgbToOklch(paintedOver("--bg-sunken", paneRgb));
    let hover = rgbToOklch(paintedOver("--bg-hover", paneRgb));
    let sidebarHover = rgbToOklch(paintedOver("--bg-hover", sidebarRgb));
    let active = rgbToOklch(paintedOver("--bg-active", paneRgb));

    if (surfaceCustom) {
      const tintSource = pane.c >= 0.002 ? pane : sidebar.c >= 0.002 ? sidebar : app;
      const tintC = Math.min(tintSource.c, 0.025);
      const tintH = tintSource.h;

      const pickDarkStep = (liftDelta: number, liftFloor: number, dropDelta: number): Oklch => {
        const lifted = settle({
          l: Math.max(liftFloor, pane.l + liftDelta),
          c: tintC,
          h: tintH,
          alpha: 1,
        });

        if (paintContrast(inkPaint, oklchToRgb(lifted)) >= TARGET_CONTRAST) return lifted;

        return clampSurface(
          { l: Math.max(0.1, pane.l - dropDelta), c: tintC, h: tintH, alpha: 1 },
          inkPaint,
          "darker",
        );
      };

      const derivedSunken = darkInk
        ? clampSurface(
            {
              l: Math.max(0.84, Math.min(0.96, pane.l - 0.045)),
              c: tintC,
              h: tintH,
              alpha: 1,
            },
            inkPaint,
            "lighter",
          )
        : clampSurface(
            {
              l: pane.l < 0.16 ? Math.max(0.16, pane.l + 0.06) : Math.max(0.12, pane.l - 0.06),
              c: tintC,
              h: tintH,
              alpha: 1,
            },
            inkPaint,
            "darker",
          );

      const derivedHover = darkInk
        ? clampSurface(
            { l: Math.max(0.82, pane.l - 0.06), c: tintC, h: tintH, alpha: 1 },
            inkPaint,
            "lighter",
          )
        : pickDarkStep(0.04, 0.2, 0.04);

      const derivedActive = darkInk
        ? clampSurface(
            { l: Math.max(0.79, pane.l - 0.085), c: tintC, h: tintH, alpha: 1 },
            inkPaint,
            "lighter",
          )
        : pickDarkStep(0.07, 0.24, 0.07);

      const setIfUncustomised = (name: string, value: Oklch) => {
        if (!Object.hasOwn(custom, name) || custom[name] === undefined) {
          derived[name] = formatOklch(value);
        }
      };

      setIfUncustomised("--bg-sunken", derivedSunken);
      setIfUncustomised("--bg-hover", derivedHover);
      setIfUncustomised("--bg-active", derivedActive);
      setIfUncustomised("--bg-skeleton", derivedActive);

      if (!Object.hasOwn(custom, "--bg-sunken")) sunken = derivedSunken;

      if (!Object.hasOwn(custom, "--bg-hover")) {
        hover = derivedHover;
        sidebarHover = derivedHover;
      }

      if (!Object.hasOwn(custom, "--bg-active")) active = derivedActive;
    }

    const surfaces: readonly Oklch[] = [
      app,
      sidebar,
      pane,
      raised,
      selected,
      sunken,
      hover,
      sidebarHover,
      active,
    ];

    const textDirection = darkInk ? "darker" : "lighter";

    if (
      (Object.hasOwn(custom, "--text") || anySurfaceCustom) &&
      !Object.hasOwn(custom, "--text-strong")
    ) {
      const candidate: Oklch = darkInk
        ? { l: Math.max(0, textOklch.l - 0.04), c: textOklch.c, h: textOklch.h, alpha: 1 }
        : {
            l: Math.min(1, textOklch.l + 0.06),
            c: textOklch.c * 0.5,
            h: textOklch.h,
            alpha: 1,
          };

      derived["--text-strong"] = formatOklch(clampLightness(candidate, surfaces, textDirection));
    }

    if (
      (Object.hasOwn(custom, "--text-muted") || anySurfaceCustom) &&
      !Object.hasOwn(custom, "--text-faint")
    ) {
      const userSetMuted = Object.hasOwn(custom, "--text-muted");
      const mutedPaint = paintOf("--text-muted");
      const effectiveMutedPaint = mutedPaint.alpha > 0 ? mutedPaint : basePaintOf("--text-muted");

      const muted = rgbToOklch(effectiveMutedPaint.rgb);

      const darkMuted = userSetMuted
        ? paintContrast(effectiveMutedPaint, WHITE_RGB) >=
          paintContrast(effectiveMutedPaint, BLACK_RGB)
        : darkInk;

      const mutedDir = darkMuted ? "darker" : "lighter";

      const candidate: Oklch = darkMuted
        ? { l: Math.min(0.65, muted.l + 0.05), c: muted.c, h: muted.h, alpha: 1 }
        : { l: Math.max(0.45, muted.l - 0.05), c: muted.c, h: muted.h, alpha: 1 };

      // When the user only customized surfaces (not --text-muted), always clamp --text-faint to
      // legible contrast on the effective surfaces instead of copying a failing default muted ink.
      const faint =
        !userSetMuted || weakest(muted, surfaces) >= TARGET_CONTRAST
          ? clampLightness(candidate, surfaces, mutedDir)
          : settle(muted);

      derived["--text-faint"] = formatOklch(faint);
    }

    if (
      (Object.hasOwn(custom, "--border") || surfaceCustom) &&
      !Object.hasOwn(custom, "--border-strong")
    ) {
      const border = rgbToOklch(paintedOver("--border", paneRgb));

      const strongL = darkInk ? Math.max(0.15, border.l - 0.05) : Math.min(0.85, border.l + 0.04);

      derived["--border-strong"] = formatOklch(
        settle({ l: strongL, c: border.c, h: border.h, alpha: 1 }),
      );
    }

    if (
      hasAny(custom, ["--accent", "--accent-solid", "--bg-pane"]) &&
      !Object.hasOwn(custom, "--accent-soft")
    ) {
      const accentToken = Object.hasOwn(custom, "--accent")
        ? "--accent"
        : Object.hasOwn(custom, "--accent-solid")
          ? "--accent-solid"
          : "--accent";

      const accent = rgbToOklch(paintedOver(accentToken, paneRgb));
      const linkPaint = paintOf("--accent");
      const effectiveLinkPaint = linkPaint.alpha > 0 ? linkPaint : basePaintOf("--accent");

      const darkLink =
        paintContrast(effectiveLinkPaint, WHITE_RGB) >=
        paintContrast(effectiveLinkPaint, BLACK_RGB);

      const soft = clampSurface(
        {
          l: darkLink
            ? Math.min(0.96, Math.max(0.88, pane.l - 0.045))
            : Math.min(0.36, Math.max(0.24, pane.l + 0.07)),
          c: darkLink ? Math.min(0.04, accent.c * 0.25) : Math.min(0.07, accent.c * 0.45),
          h: accent.h,
          alpha: 1,
        },
        effectiveLinkPaint,
        darkLink ? "lighter" : "darker",
      );

      derived["--accent-soft"] = formatOklch(soft);
    }

    return derived;
  };

  const resolvedThemeTokens = (
    custom: ThemeCustomTokens,
    preset: string,
    activeTheme: PaletteTheme,
    baseOverrides?: ReadonlyMap<string, Paint>,
  ): ReadonlyMap<string, string> => {
    const activeCustom = custom[activeTheme];

    if (Object.keys(activeCustom).length === 0) return new Map();

    const derived = deriveCompanionTokens(activeCustom, preset, activeTheme, baseOverrides);

    return new Map(Object.entries({ ...derived, ...activeCustom }));
  };

  const effectiveSidebarHex = (
    custom: ThemeCustomTokens,
    preset: string,
    baseOverrides?: ThemeBaseOverrides,
  ): Readonly<Record<PaletteTheme, string>> => {
    const resolveTheme = (theme: PaletteTheme): string => {
      const canvas = theme === "light" ? WHITE_RGB : VIEWPORT_DARK_RGB;
      const overridesForTheme = baseOverrides?.[theme];

      const appRaw = Object.hasOwn(custom[theme], "--bg-app")
        ? custom[theme]["--bg-app"]
        : undefined;

      const appPaint =
        (appRaw === undefined ? null : parseColour(appRaw)) ??
        overridesForTheme?.get("--bg-app") ??
        presetPaint("--bg-app", preset, theme);

      const bodyAppRgb =
        appPaint.alpha < 1 ? composite(appPaint.rgb, appPaint.alpha, canvas) : appPaint.rgb;

      const appRgb =
        appPaint.alpha < 1 ? composite(appPaint.rgb, appPaint.alpha, bodyAppRgb) : appPaint.rgb;

      const sbRaw = Object.hasOwn(custom[theme], "--bg-sidebar")
        ? custom[theme]["--bg-sidebar"]
        : undefined;

      const sbPaint =
        (sbRaw === undefined ? null : parseColour(sbRaw)) ??
        overridesForTheme?.get("--bg-sidebar") ??
        presetPaint("--bg-sidebar", preset, theme);

      const sbRgb = sbPaint.alpha < 1 ? composite(sbPaint.rgb, sbPaint.alpha, appRgb) : sbPaint.rgb;

      return toHex(sbRgb);
    };

    return { light: resolveTheme("light"), dark: resolveTheme("dark") };
  };

  return {
    parseColour,
    toHex,
    baseTokenPair,
    legacyTokenScope,
    resolveAccountCustomTokens,
    deriveCompanionTokens,
    resolvedThemeTokens,
    effectiveSidebarHex,
  };
}
