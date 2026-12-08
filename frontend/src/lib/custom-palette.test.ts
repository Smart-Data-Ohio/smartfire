// @vitest-environment node

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { oklchToRgb, rgbToOklch } from "./color.ts";
import {
  CONTRAST_PAIRS,
  type ColourReader,
  type ContrastResult,
  type CustomTokens,
  contrastReport,
  customTokensPatch,
  deriveCompanionTokens,
  effectiveSidebarHex,
  formatRatio,
  legacyTokenScope,
  normalizeHex,
  PALETTE_FIELDS,
  parseColour,
  parseComputed,
  presetColours,
  presetPaints,
  resetField,
  resolveAccountCustomTokens,
  resolvedThemeTokens,
  sameThemeTokens,
  sameTokens,
  setFieldColour,
  type ThemeCustomTokens,
  themeColours,
  themePaints,
  tokensPayload,
} from "./custom-palette.ts";
import { PALETTES, type PalettePreset } from "./palette.ts";

const field = (token: string) => {
  const found = PALETTE_FIELDS.find((candidate) => candidate.token === token);

  if (found === undefined) throw new Error(`no field ${token}`);

  return found;
};

/** Exact ChronarPay light custom palette from the mobile bug report (on the Ocean base preset). */
const CHRONARPAY_LIGHT: CustomTokens = {
  "--bg-app": "#eef1f5",
  "--bg-sidebar": "#eef1f5",
  "--bg-pane": "#ffffff",
  "--bg-selected": "#e8eaff",
  "--text": "#0d0d12",
  "--text-muted": "#596273",
  "--accent-solid": "#4353ff",
  "--accent": "#3442d9",
  "--border": "#d5dae2",
};

describe("colour parsing and OKLCH conversion", () => {
  it("reads the hex and rgb forms the server accepts", () => {
    expect(parseColour("#abc")).toEqual({ rgb: { r: 170, g: 187, b: 204 }, alpha: 1 });
    expect(parseColour("#4F46E5")).toEqual({ rgb: { r: 79, g: 70, b: 229 }, alpha: 1 });
    expect(parseColour("#00000080")?.alpha).toBeCloseTo(0.5, 2);
    expect(parseColour("rgb(0, 255, 10)")).toEqual({ rgb: { r: 0, g: 255, b: 10 }, alpha: 1 });
    expect(parseColour("rgb(10% 20% 30% / 50%)")).toEqual({
      rgb: { r: 26, g: 51, b: 77 },
      alpha: 0.5,
    });
    expect(parseColour("rgba(10, 20, 30, .5)")?.alpha).toBe(0.5);
  });

  it("refuses what the server refuses", () => {
    for (const value of [
      "red",
      "#12",
      "#12345",
      "rgb(256, 0, 0)",
      "rgb(1 / 2 3)",
      "rgb(1, 2)",
      "rgba(1, 2, 3)",
      "rgb(1 2 / 0.5)",
      "rgb(1 2 3 / 0.5 / 0.5)",
    ]) {
      expect(parseColour(value), value).toBeNull();
    }
  });

  it("normalizes typed hex to #rrggbb", () => {
    expect(normalizeHex("ABC")).toBe("#aabbcc");
    expect(normalizeHex(" #4F46E5 ")).toBe("#4f46e5");
    expect(normalizeHex("#4f46e")).toBeNull();
    expect(normalizeHex("blue")).toBeNull();
  });

  it("round-trips sRGB colours through OKLCH", () => {
    for (const hex of [
      "#000000",
      "#ffffff",
      "#eef1f5",
      "#0d0d12",
      "#4353ff",
      "#c51e21",
      "#137738",
    ]) {
      const rgb = parseColour(hex)?.rgb;

      if (rgb === undefined) throw new Error(hex);
      expect(oklchToRgb(rgbToOklch(rgb)), hex).toEqual(rgb);
    }
  });
});

/** Both themes' effective paints (preserving foreground alpha) for `tokens` over `preset`. */
function both(tokens: ThemeCustomTokens, preset: PalettePreset = "smartfire", read?: ColourReader) {
  return themePaints(
    tokens,
    {
      light: presetPaints(preset, "light", read),
      dark: presetPaints(preset, "dark", read),
    },
    preset,
  );
}

/** Both themes' opaque swatch colours for `tokens` over `preset`. */
function bothSwatches(
  tokens: ThemeCustomTokens,
  preset: PalettePreset = "smartfire",
  read?: ColourReader,
) {
  return themeColours(
    tokens,
    {
      light: presetPaints(preset, "light", read),
      dark: presetPaints(preset, "dark", read),
    },
    preset,
  );
}

const pairOf = (report: readonly ContrastResult[], foreground: string, background: string) =>
  report.find((result) => result.foreground === foreground && result.background === background);

describe("legacy flat tokens polarity scoping", () => {
  it("scopes ChronarPay light surfaces to light only so dark mobile stays dark and readable", () => {
    expect(legacyTokenScope(CHRONARPAY_LIGHT)).toBe("light");
    expect(resolveAccountCustomTokens({ tokens: CHRONARPAY_LIGHT })).toEqual({
      light: CHRONARPAY_LIGHT,
      dark: {},
    });
  });

  it("scopes dark surfaces and light text to dark only", () => {
    expect(legacyTokenScope({ "--bg-pane": "#121218", "--text": "#eef1f5" })).toBe("dark");
    expect(legacyTokenScope({ "--bg-sidebar": "#10141c" })).toBe("dark");
    expect(legacyTokenScope({ "--text": "#f0f0f5" })).toBe("dark");
  });

  it("scopes dark-text-only overrides to light and accent-only overrides to both", () => {
    expect(legacyTokenScope({ "--text": "#111111" })).toBe("light");
    expect(legacyTokenScope({ "--accent-solid": "#c2410c", "--mention-bg": "#fff0c0" })).toBe(
      "both",
    );
    expect(resolveAccountCustomTokens({ tokens: { "--accent-solid": "#c2410c" } })).toEqual({
      light: { "--accent-solid": "#c2410c" },
      dark: { "--accent-solid": "#c2410c" },
    });
  });

  it("layers explicit lightTokens and darkTokens over legacy tokens independently", () => {
    const resolved = resolveAccountCustomTokens({
      tokens: { "--accent-solid": "#c2410c" },
      lightTokens: { "--bg-pane": "#ffffff" },
      darkTokens: { "--bg-pane": "#12151e", "--accent-solid": "#ff6a33" },
    });

    expect(resolved).toEqual({
      light: { "--accent-solid": "#c2410c", "--bg-pane": "#ffffff" },
      dark: { "--accent-solid": "#ff6a33", "--bg-pane": "#12151e" },
    });
  });

  it("ignores transparent surfaces when scoping legacy tokens and keeps cards legible", () => {
    expect(legacyTokenScope({ "--bg-pane": "#0000", "--text": "#111111" })).toBe("light");
    expect(legacyTokenScope({ "--bg-pane": "rgba(0, 0, 0, 0.08)", "--text": "#111111" })).toBe(
      "light",
    );
    expect(legacyTokenScope({ "--bg-pane": "#0000", "--text": "#f0f0f5" })).toBe("dark");

    const account = resolveAccountCustomTokens({
      tokens: { "--bg-pane": "#0000", "--text": "#111111" },
    });

    expect(account).toEqual({
      light: { "--bg-pane": "#0000", "--text": "#111111" },
      dark: {},
    });

    const colours = both(account, "smartfire");
    const cards = pairOf(contrastReport(colours.light), "--text", "--bg-sunken");

    expect(cards?.ratio).toBeGreaterThanOrEqual(4.5);
  });

  it("matches Rust percentage rounding for rgb(70% 50% 0%) boundary luminance", () => {
    expect(parseColour("rgb(70% 50% 0%)")).toEqual({
      rgb: { r: 179, g: 128, b: 0 },
      alpha: 1,
    });
    expect(legacyTokenScope({ "--bg-pane": "rgb(70% 50% 0%)" })).toBe("light");
  });

  it("matches Rust scientific notation and multiline CSS whitespace in rgb()", () => {
    expect(parseColour("rgb(1e2 0 0)")).toEqual({ rgb: { r: 100, g: 0, b: 0 }, alpha: 1 });
    expect(parseColour("rgb(+2.5e2 1e2 0 / 5e-1)")).toEqual({
      rgb: { r: 250, g: 100, b: 0 },
      alpha: 0.5,
    });
    expect(legacyTokenScope({ "--bg-pane": "rgb(1e2 0 0)" })).toBe("dark");

    expect(parseColour("rgb(255\n255 255)")).toEqual({ rgb: { r: 255, g: 255, b: 255 }, alpha: 1 });
    expect(parseColour("rgb(255,\t255,\n255)")).toEqual({
      rgb: { r: 255, g: 255, b: 255 },
      alpha: 1,
    });
    expect(legacyTokenScope({ "--bg-pane": "rgb(255\n255 255)" })).toBe("light");
  });
});

describe("companion derivation and root light-dark pairs", () => {
  it("derives legible light companions for ChronarPay on Ocean and leaves dark untouched", () => {
    const account = resolveAccountCustomTokens({ tokens: CHRONARPAY_LIGHT });
    const lightDerived = deriveCompanionTokens(account.light, "ocean", "light");
    const darkDerived = deriveCompanionTokens(account.dark, "ocean", "dark");

    expect(Object.keys(lightDerived).sort()).toEqual([
      "--accent-soft",
      "--bg-active",
      "--bg-hover",
      "--bg-skeleton",
      "--bg-sunken",
      "--border-strong",
      "--text-faint",
      "--text-strong",
    ]);
    expect(darkDerived).toEqual({});

    const lightRoot = resolvedThemeTokens(account, "ocean", "light");
    const darkRoot = resolvedThemeTokens(account, "ocean", "dark");

    // Light mode gets ChronarPay overrides + light companions; dark mode gets ZERO custom inline
    // overrides so Ocean dark and any workspace custom CSS cascade untouched.
    expect(lightRoot.get("--bg-pane")).toBe("#ffffff");
    expect(lightRoot.get("--text")).toBe("#0d0d12");
    expect(lightRoot.get("--bg-sunken")).toMatch(/^oklch\(95\.\d% /);
    expect(lightRoot.get("--bg-hover")).toMatch(/^oklch\(94\.\d% /);
    expect(lightRoot.get("--text-strong")).toMatch(/^oklch\(/);
    expect(lightRoot.get("--accent-soft")).toMatch(/^oklch\(9\d\.\d% /);
    expect([...darkRoot.entries()]).toEqual([]);

    // Every contrast pair holds WCAG AA in BOTH light (ChronarPay) and dark (Ocean dark).
    const colours = both(account, "ocean");
    const lowLight = contrastReport(colours.light).filter((result) => !result.passes);
    const lowDark = contrastReport(colours.dark).filter((result) => !result.passes);

    expect(lowLight.map((result) => `${result.label} ${formatRatio(result.ratio)}`)).toEqual([]);
    expect(lowDark.map((result) => `${result.label} ${formatRatio(result.ratio)}`)).toEqual([]);
  });

  it("derives legible dark companions for custom dark themes including OLED pure black", () => {
    const oledDark: CustomTokens = {
      "--bg-app": "#000000",
      "--bg-sidebar": "#070709",
      "--bg-pane": "#000000",
      "--bg-raised": "#14141a",
      "--bg-selected": "#1c2340",
      "--text": "#f2f4f8",
      "--text-muted": "#a1a8b8",
      "--accent-solid": "#4353ff",
      "--accent": "#8c98ff",
      "--border": "#262833",
    };

    const derived = deriveCompanionTokens(oledDark, "smartfire", "dark");

    expect(derived["--bg-sunken"]).toMatch(/^oklch\(16\.0% /);
    expect(derived["--bg-hover"]).toMatch(/^oklch\(20\.0% /);
    expect(derived["--bg-active"]).toMatch(/^oklch\(24\.0% /);

    const colours = both({ light: {}, dark: oledDark }, "smartfire");
    const lowDark = contrastReport(colours.dark).filter((result) => !result.passes);

    expect(lowDark.map((result) => `${result.label} ${formatRatio(result.ratio)}`)).toEqual([]);
  });

  it("never overwrites an explicitly customised companion token", () => {
    const derived = deriveCompanionTokens(
      { "--bg-pane": "#ffffff", "--bg-sunken": "#fafafa" },
      "smartfire",
      "light",
    );

    expect(derived["--bg-sunken"]).toBeUndefined();
    expect(derived["--bg-hover"]).toBeDefined();
  });

  it("computes effective sidebar hex per theme for meta theme-color", () => {
    expect(effectiveSidebarHex({ light: CHRONARPAY_LIGHT, dark: {} }, "ocean")).toEqual({
      light: "#eef1f5",
      dark: "#0e181c",
    });
    expect(effectiveSidebarHex({ light: {}, dark: {} }, "smartfire")).toEqual({
      light: "#f1f4f6",
      dark: "#141619",
    });
    expect(
      effectiveSidebarHex({ light: { "--bg-sidebar": "#0000" }, dark: {} }, "smartfire").light,
    ).not.toBe("#000000");
    expect(
      effectiveSidebarHex(
        { light: { "--bg-sidebar": "#0000", "--bg-app": "#eef1f5" }, dark: {} },
        "smartfire",
      ).light,
    ).toBe("#eef1f5");
    expect(
      effectiveSidebarHex(
        { light: { "--bg-sidebar": "#0000ff80", "--bg-app": "#ffffff" }, dark: {} },
        "smartfire",
      ).light,
    ).toBe("#7f7fff");
    // Translucent --bg-app paints twice (body + .app-shell) over the viewport canvas.
    expect(
      effectiveSidebarHex(
        { light: { "--bg-app": "#00000080", "--bg-sidebar": "#0000" }, dark: {} },
        "smartfire",
      ).light,
    ).toBe("#3f3f3f");
  });

  it("derives legible dark companions when only dark --bg-pane is set to #666666", () => {
    for (const preset of ["smartfire", "ocean"] as const) {
      const colours = both({ light: {}, dark: { "--bg-pane": "#666666" } }, preset);
      const report = contrastReport(colours.dark);

      expect(
        pairOf(report, "--text", "--bg-sunken")?.ratio,
        `${preset} cards`,
      ).toBeGreaterThanOrEqual(4.5);
      expect(
        pairOf(report, "--text", "--bg-hover")?.ratio,
        `${preset} hover`,
      ).toBeGreaterThanOrEqual(4.5);
      expect(
        pairOf(report, "--text-strong", "--bg-sidebar")?.ratio,
        `${preset} unread sidebar`,
      ).toBeGreaterThanOrEqual(4.5);
      expect(
        pairOf(report, "--text-faint", "--bg-pane")?.ratio,
        `${preset} faint text`,
      ).toBeGreaterThanOrEqual(4.5);
      expect(
        pairOf(report, "--accent", "--accent-soft")?.ratio,
        `${preset} soft accent`,
      ).toBeGreaterThanOrEqual(4.5);
    }
  });

  it("derives legible companions for translucent white text on black and workspace white text on dark light-mode pane", () => {
    const translucent = both({
      light: {},
      dark: { "--bg-pane": "#000000", "--text": "#ffffff75" },
    });

    const translucentReport = contrastReport(translucent.dark);

    expect(pairOf(translucentReport, "--text", "--bg-pane")?.ratio).toBeGreaterThanOrEqual(4.5);
    expect(pairOf(translucentReport, "--text", "--bg-sunken")?.ratio).toBeGreaterThanOrEqual(4.5);
    expect(pairOf(translucentReport, "--text", "--bg-hover")?.ratio).toBeGreaterThanOrEqual(4.5);

    const workspaceWhiteInk: ColourReader = (token) =>
      token === "--text" ? "rgb(255, 255, 255)" : null;

    const workspace = both(
      { light: { "--bg-pane": "#222222" }, dark: {} },
      "smartfire",
      workspaceWhiteInk,
    );

    const workspaceReport = contrastReport(workspace.light);

    expect(pairOf(workspaceReport, "--text", "--bg-sunken")?.ratio).toBeGreaterThanOrEqual(4.5);
    expect(pairOf(workspaceReport, "--text", "--bg-hover")?.ratio).toBeGreaterThanOrEqual(4.5);
    expect(pairOf(workspaceReport, "--text-faint", "--bg-pane")?.ratio).toBeGreaterThanOrEqual(4.5);
  });
});

describe("contrast", () => {
  it("measures WCAG 2 ratios and shows them rounded down", () => {
    const colours = both({ light: { "--text": "#000000", "--bg-pane": "#ffffff" }, dark: {} });
    const text = pairOf(contrastReport(colours.light), "--text", "--bg-pane");

    expect(text?.ratio).toBeCloseTo(21, 5);
    expect(text?.label).toBe("Primary text on messages");
    expect(formatRatio(4.4999)).toBe("4.4:1");
    expect(formatRatio(4.5)).toBe("4.5:1");
  });

  it.each(PALETTES.map((palette) => ({ palette: palette.value })))(
    "raises no warning for the $palette preset in either theme",
    ({ palette }) => {
      const colours = both({ light: {}, dark: {} }, palette);

      for (const theme of ["light", "dark"] as const) {
        const low = contrastReport(colours[theme]).filter((result) => !result.passes);

        expect(
          low.map((result) => `${theme} ${result.label} ${formatRatio(result.ratio)}`),
        ).toEqual([]);
      }
    },
  );

  it("warns below 4.5:1 for text and below 3:1 for the accent against the pane", () => {
    const colours = both({
      light: { "--text-muted": "#999999", "--accent-solid": "#d0d0ff" },
      dark: {},
    });

    const low = contrastReport(colours.light).filter((result) => !result.passes);

    expect(low.map((result) => [result.foreground, result.background, result.minimum])).toEqual([
      ["--text-muted", "--bg-pane", 4.5],
      ["--text-muted", "--bg-sidebar", 4.5],
      ["--text-faint", "--bg-pane", 4.5],
      ["--on-accent", "--accent-solid", 4.5],
      ["--accent-solid", "--bg-pane", 3],
    ]);
    expect(CONTRAST_PAIRS.filter((pair) => pair.minimum === 3)).toHaveLength(1);
    // Dark theme stays untouched and passes every check.
    expect(contrastReport(colours.dark).filter((result) => !result.passes)).toEqual([]);
  });

  it("composites translucent preset mention wash over a customised dark messages pane", () => {
    const colours = both({ light: {}, dark: { "--bg-pane": "#ffffff", "--text": "#0d0d12" } });
    // Dark's --mention-bg is oklch(82% 0.12 85 / 8%); over a white pane it stays near-white,
    // not pre-baked over the dark preset pane.
    const mention = pairOf(contrastReport(colours.dark), "--text", "--mention-bg");

    expect(mention?.ratio).toBeGreaterThan(15);
  });

  it("measures against the colours the page computes, workspace CSS included", () => {
    // Workspace CSS `:root { --bg-pane: #000000; }`: the computed pane is black in both themes.
    const read: ColourReader = (token) => (token === "--bg-pane" ? "rgb(0, 0, 0)" : null);
    const colours = both({ light: { "--text": "#000000" }, dark: {} }, "smartfire", read);
    const report = contrastReport(colours.light);

    expect(pairOf(report, "--text", "--bg-pane")?.ratio).toBeCloseTo(1, 5);
    expect(presetColours("smartfire", "light", read).get("--bg-pane")).toBe("#000000");
    // Unreadable answers fall back to the palette's own colour.
    expect(presetColours("smartfire", "light", read).get("--bg-app")).toBe(
      presetColours("smartfire", "light").get("--bg-app"),
    );
  });

  it("reads computed oklch and color(srgb) values, with their alpha", () => {
    const read: ColourReader = (token) =>
      ({
        "--bg-sidebar": "oklch(0 0 0)",
        "--bg-raised": "color(srgb 1 1 1)",
        "--mention-bg": "oklch(1 0 0 / 0.5)",
        "--bg-pane": "rgb(0, 0, 0)",
      })[token] ?? null;

    const light = presetColours("smartfire", "light", read);

    expect(light.get("--bg-sidebar")).toBe("#000000");
    expect(light.get("--bg-raised")).toBe("#ffffff");
    expect(light.get("--mention-bg")).toBe("#808080");
  });

  it("paints a translucent custom colour over the messages pane", () => {
    const colours = bothSwatches({
      light: { "--bg-pane": "#000000", "--mention-bg": "#ffffff80" },
      dark: {},
    });

    expect(colours.light.get("--mention-bg")).toEqual({ r: 128, g: 128, b: 128 });
  });

  it("composites transparent foreground text over each pair's actual background", () => {
    const colours = both({
      light: { "--bg-sidebar": "#111111", "--bg-pane": "#ffffff", "--text": "#00000000" },
      dark: {},
    });

    const report = contrastReport(colours.light);

    expect(pairOf(report, "--text", "--bg-sidebar")?.ratio).toBeCloseTo(1, 5);
    expect(pairOf(report, "--text", "--bg-pane")?.ratio).toBeCloseTo(1, 5);
  });

  it("checks translucent --bg-hover over --bg-sidebar and double-painted --bg-app over canvas", () => {
    const hoverColours = both({
      light: {
        "--text": "#000000",
        "--bg-hover": "#0008",
        "--bg-pane": "#ffffff",
        "--bg-sidebar": "#aaaaaa",
      },
      dark: {},
    });

    const hoverResult = pairOf(contrastReport(hoverColours.light), "--text", "--bg-hover");

    expect(hoverResult?.passes).toBe(false);
    expect(hoverResult?.ratio).toBeLessThan(2.7);

    const appColours = both({
      light: { "--text": "#000000", "--bg-app": "#00000080" },
      dark: {},
    });

    const appResult = pairOf(contrastReport(appColours.light), "--text", "--bg-app");

    expect(appResult?.passes).toBe(false);
    expect(appResult?.ratio).toBeLessThan(2.2);
  });

  it("checks transparent cards over Settings' double-painted --bg-pane backdrop", () => {
    const colours = both({
      light: {
        "--bg-app": "#ffffff",
        "--bg-pane": "#00000080",
        "--bg-sunken": "#00000000",
        "--text": "#000000",
      },
      dark: {},
    });

    const cards = pairOf(contrastReport(colours.light), "--text", "--bg-sunken");

    expect(cards?.passes).toBe(false);
    expect(cards?.ratio).toBeLessThan(2.1);
  });

  it("composites translucent --accent-solid over each pane independently for messages and Settings contrast", () => {
    const tokens: ThemeCustomTokens = {
      light: {
        "--bg-app": "#ffffff",
        "--bg-pane": "#00000040",
        "--accent-solid": "#00000099",
        "--on-accent": "#ffffff",
      },
      dark: {},
    };

    const report = contrastReport(both(tokens).light);
    const accentButton = pairOf(report, "--accent-solid", "--bg-pane");
    const onAccent = pairOf(report, "--on-accent", "--accent-solid");

    // Actual button contrast is ~4.67:1 on messages and ~3.57:1 on Settings (never 2.6:1).
    expect(accentButton?.passes).toBe(true);
    expect(accentButton?.ratio).toBeGreaterThanOrEqual(3.5);
    expect(onAccent?.passes).toBe(true);
    expect(onAccent?.ratio).toBeGreaterThanOrEqual(4.5);

    // Swatch hexes stay opaque RGB composited cleanly over the messages pane.
    const swatches = bothSwatches(tokens).light;

    expect(swatches.get("--accent-solid")).toEqual({ r: 76, g: 76, b: 76 });
    expect(swatches.get("--on-accent")).toEqual({ r: 255, g: 255, b: 255 });
  });

  it("parses computed color(display-p3) and color(srgb-linear) values for workspace derivation", () => {
    expect(parseComputed("color(display-p3 1 1 1)")).toEqual({
      rgb: { r: 255, g: 255, b: 255 },
      alpha: 1,
    });
    expect(parseComputed("color(display-p3 1 1 1 / 50%)")).toEqual({
      rgb: { r: 255, g: 255, b: 255 },
      alpha: 0.5,
    });
    expect(parseComputed("color(srgb-linear 0.2158605 0.2158605 0.2158605)")).toEqual({
      rgb: { r: 128, g: 128, b: 128 },
      alpha: 1,
    });

    const readP3Ink: ColourReader = (token) =>
      token === "--text" ? "color(display-p3 1 1 1)" : null;

    const p3Workspace = both(
      { light: { "--bg-pane": "#222222" }, dark: {} },
      "smartfire",
      readP3Ink,
    );

    const cards = pairOf(contrastReport(p3Workspace.light), "--text", "--bg-sunken");

    expect(cards?.passes).toBe(true);
    expect(cards?.ratio).toBeGreaterThanOrEqual(4.5);
  });
});

describe("preset colours", () => {
  it("starts from the stylesheet's colours for Smartfire and the derived ones for a preset", () => {
    const light = presetColours("smartfire", "light");

    expect(light.get("--bg-pane")).toBe("#ffffff");
    expect(light.get("--on-accent")).toBe("#ffffff");
    expect(presetColours("smartfire", "dark").get("--bg-pane")).not.toBe("#ffffff");
    expect(presetColours("ocean", "light").get("--accent-solid")).not.toBe(
      light.get("--accent-solid"),
    );

    for (const value of light.values()) expect(value).toMatch(/^#[\da-f]{6}$/);
  });
});

describe("editing tokens and patches", () => {
  it("sets and resets a colour with its companion tokens", () => {
    const danger = field("--danger-text");
    const edited = setFieldColour({ "--accent": "#123456" }, danger, "#ff0000");

    expect(edited).toEqual({
      "--accent": "#123456",
      "--danger-text": "#ff0000",
      "--danger": "#ff0000",
    });
    expect(resetField(edited, danger)).toEqual({ "--accent": "#123456" });
    expect(sameTokens(resetField(edited, danger), { "--accent": "#123456" })).toBe(true);
    expect(sameTokens(edited, { "--accent": "#123456" })).toBe(false);
    expect(sameThemeTokens({ light: edited, dark: {} }, { light: edited, dark: {} })).toBe(true);
  });

  it("saves the colours in key order, and no colours as a clear", () => {
    expect(tokensPayload({ "--text": "#111111", "--accent-solid": "#222222" })).toEqual({
      "--accent-solid": "#222222",
      "--text": "#111111",
    });
    expect(Object.keys(tokensPayload({ "--text": "#1", "--accent": "#2" }) ?? {})).toEqual([
      "--accent",
      "--text",
    ]);
    expect(tokensPayload({})).toBeNull();
  });

  it("builds minimal per-theme patches sending only edited themes", () => {
    const saved: ThemeCustomTokens = {
      light: { "--accent": "#111111" },
      dark: { "--bg-pane": "#10141c" },
    };

    expect(customTokensPatch({ light: { "--accent": "#222222" } }, saved)).toEqual({
      lightTokens: { "--accent": "#222222" },
    });

    expect(customTokensPatch({ dark: { "--accent": "#333333" } }, saved)).toEqual({
      darkTokens: { "--accent": "#333333" },
    });

    // Editing light never emits darkTokens even when dark has saved overrides or is empty.
    expect(customTokensPatch({ light: {} }, saved)).toEqual({
      lightTokens: null,
    });

    expect(customTokensPatch({ light: { "--accent": "#111111" } }, saved)).toEqual({});
  });

  it("offers only tokens the server allows", () => {
    const rust = readFileSync(
      new URL("../../../crates/db/src/models/user/profile_settings.rs", import.meta.url),
      "utf8",
    );

    const allowed = rust.split("pub const APPEARANCE_TOKENS")[1]?.split("];")[0] ?? "";

    for (const { token, also } of PALETTE_FIELDS) {
      for (const name of [token, ...(also ?? [])]) expect(allowed, name).toContain(`"${name}"`);
    }
  });
});
