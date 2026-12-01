import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Appearance } from "./appearance.ts";

const KEY = "smartfire.appearance";

/** A fresh copy of the module: its remembered state starts over for each test. */
async function load() {
  vi.resetModules();

  return import("./appearance.ts");
}

/** The shell's inline boot JSON, as the Rust shell renders it. */
function inlineBoot(theme: string, textSize: string): void {
  const script = document.createElement("script");

  script.type = "application/json";
  script.id = "boot";
  script.textContent = JSON.stringify({
    user: { id: 1, name: "Riel", avatarUrl: "/a.svg" },
    account: { name: "Smart Data" },
    theme,
    textSize,
  });
  document.head.append(script);
}

/** What's stored: this device's choices, plus the chosen palette's derived tokens. */
type Stored = Partial<Appearance> & {
  readonly paletteTokens?: Readonly<Partial<Record<`--${string}`, string>>>;
};

function stored(): Stored {
  return JSON.parse(localStorage.getItem(KEY) ?? "{}");
}

const html = () => document.documentElement;

beforeEach(() => {
  localStorage.clear();
  document.getElementById("boot")?.remove();

  for (const name of ["theme", "textSize", "density", "motion", "palette", "font"]) {
    delete html().dataset[name];
  }

  html().removeAttribute("style");
});

afterEach(() => {
  document.getElementById("boot")?.remove();
});

describe("restoreAppearance", () => {
  it("loads personal account preferences without storing them as device overrides", async () => {
    inlineBoot("dark", "default");
    const boot = document.getElementById("boot");

    if (boot === null) throw new Error("missing boot");
    boot.textContent = JSON.stringify({
      theme: "dark",
      textSize: "default",
      appearancePreferences: {
        version: 1,
        palette: "ocean",
        font: "serif",
        density: "compact",
        motion: "reduce",
        enterToSend: false,
        autoConvertEmoticons: false,
      },
    });
    const { restoreAppearance, appearanceSnapshot } = await load();
    restoreAppearance();
    expect(appearanceSnapshot()).toMatchObject({
      palette: "ocean",
      font: "serif",
      density: "compact",
      motion: "reduce",
      enterToSend: false,
      autoConvertEmoticons: false,
    });
    expect(stored()).not.toHaveProperty("palette", "ocean");
  });

  it("keeps an explicit device palette over the account preference", async () => {
    localStorage.setItem(KEY, JSON.stringify({ palette: "ember" }));
    inlineBoot("system", "default");
    const boot = document.getElementById("boot");

    if (boot === null) throw new Error("missing boot");
    boot.textContent = JSON.stringify({
      theme: "system",
      textSize: "default",
      appearancePreferences: { version: 1, palette: "ocean", font: "serif" },
    });
    const { restoreAppearance, appearanceSnapshot } = await load();
    restoreAppearance();
    expect(appearanceSnapshot()).toMatchObject({ palette: "ember", font: "serif" });
  });
  it("applies the account's theme and text size from the inline boot before the first render", async () => {
    inlineBoot("dark", "larger");
    const { restoreAppearance } = await load();

    restoreAppearance();

    expect(html().dataset.theme).toBe("dark");
    expect(html().dataset.textSize).toBe("larger");
  });

  it("lets the account's theme replace a stale theme this device remembered", async () => {
    // What the device stored before the account theme applied on boot: a bare theme.
    localStorage.setItem(KEY, JSON.stringify({ theme: "light", density: "compact" }));
    inlineBoot("dark", "default");
    const { restoreAppearance } = await load();

    restoreAppearance();

    expect(html().dataset.theme).toBe("dark");
    expect(html().dataset.density).toBe("compact");
  });

  it("keeps a theme pinned on this device over the account's", async () => {
    localStorage.setItem(KEY, JSON.stringify({ themeOverride: "light", accountTheme: "dark" }));
    inlineBoot("dark", "small");
    const { restoreAppearance } = await load();

    restoreAppearance();

    expect(html().dataset.theme).toBe("light");
    expect(html().dataset.textSize).toBe("small");
  });

  it("takes no account's theme from an earlier visit: without boot, the OS decides", async () => {
    // What an earlier person's account left behind, in either earlier format.
    localStorage.setItem(
      KEY,
      JSON.stringify({ theme: "dark", accountTheme: "dark", textSize: "large" }),
    );
    const { restoreAppearance } = await load();

    restoreAppearance();

    expect(html().dataset.theme).toBeUndefined();
    expect(html().dataset.textSize).toBe("default");
  });

  it("falls back to the system theme and default size with nothing known", async () => {
    const { restoreAppearance } = await load();

    restoreAppearance();

    expect(html().dataset.theme).toBeUndefined();
    expect(html().dataset.textSize).toBe("default");
  });

  it("ignores values it doesn't know", async () => {
    inlineBoot("sepia", "huge");
    const { restoreAppearance } = await load();

    restoreAppearance();

    expect(html().dataset.theme).toBeUndefined();
    expect(html().dataset.textSize).toBe("default");
  });

  it("ignores corrupted values that only read as a choice once turned into text", async () => {
    // Each would read as a real choice through String(): ["dark"] is "dark".
    localStorage.setItem(
      KEY,
      JSON.stringify({
        themeOverride: ["dark"],
        density: ["compact"],
        motion: ["reduce"],
        palette: ["ocean"],
        font: ["serif"],
      }),
    );
    const boot = document.createElement("script");

    boot.type = "application/json";
    boot.id = "boot";
    boot.textContent = JSON.stringify({ theme: ["light"], textSize: ["larger"] });
    document.head.append(boot);
    const { restoreAppearance, appearanceSnapshot } = await load();

    restoreAppearance();

    expect(appearanceSnapshot()).toMatchObject({
      theme: "system",
      themeOverride: null,
      accountTheme: "system",
      textSize: "default",
      density: "comfortable",
      motion: "system",
      palette: "smartfire",
      font: "inter",
    });
    expect(html().dataset.theme).toBeUndefined();
    expect(html().dataset.textSize).toBe("default");
    expect(html().dataset.density).toBeUndefined();
    expect(html().dataset.palette).toBeUndefined();
  });
});

describe("applyAccountAppearance", () => {
  it("keeps failed device edits through later edits and merges another tab's stored choices", async () => {
    localStorage.setItem(KEY, JSON.stringify({ palette: "ocean" }));
    const a = await load();
    a.restoreAppearance();

    const writes = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("Quota exceeded", "QuotaExceededError");
    });

    try {
      a.setPalette("ember");
      a.setThemeOverride("light");
      a.setFont("mono");
      expect(a.appearanceSnapshot()).toMatchObject({
        palette: "ember",
        theme: "light",
        font: "mono",
      });
      writes.mockRestore();
      localStorage.setItem(KEY, JSON.stringify({ palette: "ocean", motion: "reduce" }));
      window.dispatchEvent(new StorageEvent("storage", { key: KEY, storageArea: localStorage }));
      expect(a.appearanceSnapshot()).toMatchObject({
        palette: "ember",
        theme: "light",
        font: "mono",
        motion: "reduce",
      });
      a.setDensity("compact");
      expect(stored()).toMatchObject({
        palette: "ember",
        themeOverride: "light",
        font: "mono",
        motion: "reduce",
        density: "compact",
      });
      localStorage.setItem(KEY, JSON.stringify({ palette: "forest" }));
      window.dispatchEvent(new StorageEvent("storage", { key: KEY, storageArea: localStorage }));
      expect(a.appearanceSnapshot().palette).toBe("forest");
    } finally {
      writes.mockRestore();
    }
  });

  it("keeps an unsaved override removal instead of restoring the stale pin", async () => {
    localStorage.setItem(KEY, JSON.stringify({ palette: "ember", themeOverride: "light" }));
    const a = await load();
    a.restoreAppearance();

    const writes = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("Quota exceeded", "QuotaExceededError");
    });

    try {
      a.setPersonalAppearanceOverride(false);
      a.setThemeOverride(null);
      a.setFont("mono");
      expect(a.appearanceSnapshot()).toMatchObject({
        palette: "smartfire",
        theme: "system",
        font: "mono",
      });
    } finally {
      writes.mockRestore();
    }
  });

  it("keeps tab A's Ember pin after tab B's account save finishes and A reloads", async () => {
    const a = await load();
    const b = await load();
    a.restoreAppearance();
    b.restoreAppearance();
    a.setPalette("ember");
    b.applyAccountAppearance({
      theme: "dark",
      textSize: "default",
      appearancePreferences: { version: 1, palette: "ocean" },
    });
    const reloaded = await load();
    reloaded.restoreAppearance();
    expect(reloaded.appearanceSnapshot().palette).toBe("ember");
  });

  it("changes only the requested override after reading another tab's choices", async () => {
    const a = await load();
    const b = await load();
    a.restoreAppearance();
    b.restoreAppearance();
    a.setPalette("ember");
    a.setThemeOverride("light");
    b.setFont("mono");
    expect(stored()).toMatchObject({ palette: "ember", themeOverride: "light", font: "mono" });
    a.setMotion("reduce");
    expect(stored()).toMatchObject({
      palette: "ember",
      themeOverride: "light",
      font: "mono",
      motion: "reduce",
    });
  });

  it("applies other tabs' storage changes and clears without writing back", async () => {
    const b = await load();
    b.restoreAppearance();
    b.applyAccountAppearance({
      theme: "dark",
      textSize: "default",
      appearancePreferences: { version: 1, palette: "ocean" },
    });
    const writes = vi.spyOn(Storage.prototype, "setItem");
    localStorage.setItem(
      KEY,
      JSON.stringify({ palette: "ember", font: "mono", themeOverride: "light" }),
    );
    writes.mockClear();
    window.dispatchEvent(new StorageEvent("storage", { key: KEY, storageArea: localStorage }));
    expect(b.appearanceSnapshot()).toMatchObject({
      palette: "ember",
      font: "mono",
      theme: "light",
    });
    expect(writes).not.toHaveBeenCalled();
    localStorage.clear();
    window.dispatchEvent(new StorageEvent("storage", { key: null, storageArea: localStorage }));
    expect(b.appearanceSnapshot()).toMatchObject({
      palette: "ocean",
      font: "inter",
      theme: "dark",
    });
    expect(writes).not.toHaveBeenCalled();
    writes.mockRestore();
  });

  it("shows the account's theme and size without writing device storage", async () => {
    const { applyAccountAppearance } = await load();

    applyAccountAppearance({ theme: "dark", textSize: "smaller" });

    expect(html().dataset.theme).toBe("dark");
    expect(html().dataset.textSize).toBe("smaller");
    // Only this device's own choices are stored: the classic pages read the pin, and the next
    // person to sign in on this browser must not inherit this account's theme.
    expect(localStorage.getItem(KEY)).toBeNull();
  });

  it("leaves a device's pinned theme on screen", async () => {
    const { applyAccountAppearance, setThemeOverride } = await load();

    setThemeOverride("light");
    applyAccountAppearance({ theme: "dark", textSize: "default" });

    expect(html().dataset.theme).toBe("light");
    expect(stored()).toEqual({
      themeOverride: "light",
    });
  });
});

describe("setThemeOverride", () => {
  it("pins a theme on this device, and clearing it goes back to the account's", async () => {
    const { applyAccountAppearance, setThemeOverride } = await load();

    applyAccountAppearance({ theme: "dark", textSize: "default" });
    setThemeOverride("system");
    expect(html().dataset.theme).toBeUndefined();

    setThemeOverride(null);
    expect(html().dataset.theme).toBe("dark");
    expect(stored()).toMatchObject({ themeOverride: null });
    expect(stored()).not.toHaveProperty("theme");
  });
});

describe("appearanceSnapshot", () => {
  it("reports the theme on screen, the device's pin and the account's choices", async () => {
    const { applyAccountAppearance, setThemeOverride, appearanceSnapshot } = await load();

    applyAccountAppearance({ theme: "dark", textSize: "large" });
    setThemeOverride("light");

    expect(appearanceSnapshot()).toMatchObject({
      theme: "light",
      themeOverride: "light",
      accountTheme: "dark",
      textSize: "large",
    });
  });
});

describe("palette and font", () => {
  it("paints a palette's tokens on the page and remembers it for this device", async () => {
    const { setPalette } = await load();

    setPalette("ember");

    expect(html().dataset.palette).toBe("ember");
    expect(html().style.getPropertyValue("--bg-pane")).toMatch(/^light-dark\(oklch/);
    expect(html().style.getPropertyValue("--accent")).toMatch(/^light-dark\(oklch/);
    expect(stored()).toMatchObject({ palette: "ember" });
    // Only the name: index.html carries every palette's tokens, built from the same presets.
    expect(stored()).not.toHaveProperty("paletteTokens");
  });

  it("ignores tokens an earlier version stored, and drops them at the next change", async () => {
    localStorage.setItem(
      KEY,
      JSON.stringify({
        palette: "ember",
        paletteTokens: { "--text-body": "0px", "--accent": "light-dark(red, red)" },
      }),
    );
    const { restoreAppearance, setFont } = await load();
    const { paletteTokens } = await import("./palette.ts");

    restoreAppearance();

    expect(html().style.getPropertyValue("--text-body")).toBe("");
    expect(html().style.getPropertyValue("--accent")).toBe(paletteTokens("ember").get("--accent"));

    setFont("serif");

    expect(stored()).toMatchObject({ palette: "ember", font: "serif" });
    expect(stored()).not.toHaveProperty("paletteTokens");
  });

  it("goes back to the stylesheet's colours with Smartfire's palette", async () => {
    const { setPalette } = await load();

    setPalette("forest");
    setPalette("smartfire");

    expect(html().dataset.palette).toBeUndefined();
    expect(html().style.getPropertyValue("--bg-pane")).toBe("");
  });

  it("sets the font on the page, Inter being the default", async () => {
    const { setFont } = await load();

    setFont("atkinson");
    expect(html().dataset.font).toBe("atkinson");

    setFont("inter");
    expect(html().dataset.font).toBeUndefined();
    expect(stored()).toMatchObject({ font: "inter" });
  });

  it("restores this device's palette and font before the first render", async () => {
    localStorage.setItem(
      KEY,
      JSON.stringify({ accountTheme: "dark", palette: "ocean", font: "serif" }),
    );
    inlineBoot("dark", "default");
    const { restoreAppearance } = await load();

    restoreAppearance();

    expect(html().dataset.palette).toBe("ocean");
    expect(html().style.getPropertyValue("--accent")).not.toBe("");
    expect(html().dataset.font).toBe("serif");
  });

  it("ignores a palette or font it doesn't know", async () => {
    localStorage.setItem(
      KEY,
      JSON.stringify({ accountTheme: "light", palette: "neon", font: "comic" }),
    );
    const { restoreAppearance, appearanceSnapshot } = await load();

    restoreAppearance();

    expect(html().dataset.palette).toBeUndefined();
    expect(html().dataset.font).toBeUndefined();
    expect(appearanceSnapshot()).toMatchObject({ palette: "smartfire", font: "inter" });
  });
});

describe("custom palette colours", () => {
  const EDITOR = Symbol("editor");

  const account = (
    prefs: {
      readonly tokens?: Readonly<Record<string, string>>;
      readonly lightTokens?: Readonly<Record<string, string>>;
      readonly darkTokens?: Readonly<Record<string, string>>;
    } = {},
  ) => ({
    theme: "system" as const,
    textSize: "default" as const,
    appearancePreferences: { version: 1, palette: "ocean", ...prefs },
  });

  it("shows legacy accent-only tokens in both themes and reports them", async () => {
    const { applyAccountAppearance, appearanceSnapshot } = await load();
    const { paletteTokens } = await import("./palette.ts");

    applyAccountAppearance(
      account({ tokens: { "--accent-solid": "#123abc", "--mention-bg": "#fff0c0" } }),
    );

    expect(html().style.getPropertyValue("--accent-solid")).toBe("#123abc");
    expect(html().style.getPropertyValue("--mention-bg")).toBe("#fff0c0");
    expect(html().style.getPropertyValue("--bg-pane")).toBe(
      paletteTokens("ocean").get("--bg-pane"),
    );
    expect(appearanceSnapshot().customTokens).toEqual({
      light: { "--accent-solid": "#123abc", "--mention-bg": "#fff0c0" },
      dark: { "--accent-solid": "#123abc", "--mention-bg": "#fff0c0" },
    });
  });

  it("scopes legacy light palettes to light only, derives companions and updates theme-color", async () => {
    const lightMeta = document.createElement("meta");

    lightMeta.name = "theme-color";
    lightMeta.content = "#f1f4f6";
    lightMeta.dataset.scheme = "light";

    const darkMeta = document.createElement("meta");

    darkMeta.name = "theme-color";
    darkMeta.content = "#141619";
    darkMeta.dataset.scheme = "dark";
    document.head.append(lightMeta, darkMeta);

    try {
      const { applyAccountAppearance, appearanceSnapshot, setThemeOverride } = await load();
      const { paletteTokens } = await import("./palette.ts");

      applyAccountAppearance(
        account({
          tokens: {
            "--bg-app": "#eef1f5",
            "--bg-sidebar": "#eef1f5",
            "--bg-pane": "#ffffff",
            "--text": "#0d0d12",
          },
        }),
      );

      // In light mode: ChronarPay light values + derived companions apply directly.
      expect(html().style.getPropertyValue("--bg-pane")).toBe("#ffffff");
      expect(html().style.getPropertyValue("--text")).toBe("#0d0d12");
      expect(html().style.getPropertyValue("--bg-sunken")).toMatch(/^oklch\(95\.\d% /);
      expect(html().style.getPropertyValue("--text-strong")).toMatch(/^oklch\(/);
      expect(appearanceSnapshot().customTokens.dark).toEqual({});
      expect(lightMeta.content).toBe("#eef1f5");
      expect(darkMeta.content).toBe("#0e181c");

      // Switching to dark mode removes light overrides so Ocean dark cascades cleanly.
      setThemeOverride("dark");
      expect(html().style.getPropertyValue("--bg-pane")).toBe(
        paletteTokens("ocean").get("--bg-pane"),
      );
      expect(html().style.getPropertyValue("--text-strong")).toBe("");
    } finally {
      lightMeta.remove();
      darkMeta.remove();
    }
  });

  it("applies independent lightTokens and darkTokens per active theme", async () => {
    const { applyAccountAppearance, setThemeOverride } = await load();

    applyAccountAppearance(
      account({
        lightTokens: { "--bg-pane": "#ffffff", "--accent-solid": "#4353ff" },
        darkTokens: { "--bg-pane": "#10141c", "--accent-solid": "#7c8aff" },
      }),
    );

    expect(html().style.getPropertyValue("--bg-pane")).toBe("#ffffff");
    expect(html().style.getPropertyValue("--accent-solid")).toBe("#4353ff");

    setThemeOverride("dark");
    expect(html().style.getPropertyValue("--bg-pane")).toBe("#10141c");
    expect(html().style.getPropertyValue("--accent-solid")).toBe("#7c8aff");
  });

  it("previews edits over the account's colours, and drops them back to the preset or account", async () => {
    const {
      applyAccountAppearance,
      previewCustomTokens,
      endCustomTokenPreview,
      appearanceSnapshot,
    } = await load();

    const { paletteTokens } = await import("./palette.ts");
    const style = html().style;

    applyAccountAppearance(account({ lightTokens: { "--accent-solid": "#123abc" } }));
    previewCustomTokens(
      { light: { "--accent-solid": "#ff0000", "--danger": "#aa0000" }, dark: {} },
      EDITOR,
    );

    expect(style.getPropertyValue("--accent-solid")).toBe("#ff0000");
    expect(style.getPropertyValue("--danger")).toBe("#aa0000");
    // A preview is not saved: the account's own colours are unchanged.
    expect(appearanceSnapshot().customTokens).toEqual({
      light: { "--accent-solid": "#123abc" },
      dark: {},
    });

    // Reset to the preset: palette tokens go back to the palette's, others to the stylesheet's.
    previewCustomTokens({ light: {}, dark: {} }, EDITOR);
    expect(style.getPropertyValue("--accent-solid")).toBe(
      paletteTokens("ocean").get("--accent-solid"),
    );
    expect(style.getPropertyValue("--danger")).toBe("");

    endCustomTokenPreview(EDITOR);
    expect(style.getPropertyValue("--accent-solid")).toBe("#123abc");
  });

  it("lets only the editor that owns the preview end it", async () => {
    const { applyAccountAppearance, previewCustomTokens, endCustomTokenPreview } = await load();
    const earlier = Symbol("earlier editor");
    const later = Symbol("later editor");

    applyAccountAppearance(account({ lightTokens: { "--accent-solid": "#123abc" } }));
    previewCustomTokens({ light: { "--accent-solid": "#111111" }, dark: {} }, earlier);
    previewCustomTokens({ light: { "--accent-solid": "#222222" }, dark: {} }, later);
    endCustomTokenPreview(earlier);

    expect(html().style.getPropertyValue("--accent-solid")).toBe("#222222");
    endCustomTokenPreview(later);
    expect(html().style.getPropertyValue("--accent-solid")).toBe("#123abc");
  });

  it("reads the colours the page paints without the custom ones, in both themes", async () => {
    const { applyAccountAppearance, baseTokenColours, previewCustomTokens } = await load();

    applyAccountAppearance(account({ lightTokens: { "--mention-bg": "#123abc" } }));
    previewCustomTokens({ light: { "--mention-bg": "#ff0000" }, dark: {} }, EDITOR);
    const seen: string[] = [];

    const colours = baseTokenColours(["--mention-bg"], (probe) => {
      seen.push(
        html().style.getPropertyValue("--mention-bg"),
        html().dataset.theme ?? "",
        probe.style.colorScheme,
      );

      return "rgb(1, 2, 3)";
    });

    // The custom colours are lifted; the active theme keeps :root's real data-theme (unset under
    // system), while the inactive theme flips :root temporarily before everything is restored.
    expect(seen).toEqual(["", "", "light", "", "dark", "dark"]);
    expect(html().dataset.theme).toBeUndefined();
    expect(colours.light.get("--mention-bg")).toBe("rgb(1, 2, 3)");
    expect(colours.dark.get("--mention-bg")).toBe("rgb(1, 2, 3)");
    expect(html().style.getPropertyValue("--mention-bg")).toBe("#ff0000");
  });

  it("keeps a palette chosen on this device over the account's colours and any preview", async () => {
    const { applyAccountAppearance, previewCustomTokens, setPalette } = await load();
    const { paletteTokens } = await import("./palette.ts");

    applyAccountAppearance(account({ lightTokens: { "--accent-solid": "#123abc" } }));
    setPalette("ember");
    previewCustomTokens({ light: { "--accent-solid": "#ff0000" }, dark: {} }, EDITOR);

    expect(html().style.getPropertyValue("--accent-solid")).toBe(
      paletteTokens("ember").get("--accent-solid"),
    );
  });

  it("writes zero custom inline tokens onto html in an untouched theme and reacts to OS flips", async () => {
    const media = Object.assign(new EventTarget(), {
      media: "(prefers-color-scheme: dark)",
      matches: true,
      onchange: null,
    });

    vi.stubGlobal("matchMedia", () => media);

    try {
      const { applyAccountAppearance } = await load();

      applyAccountAppearance({
        theme: "system",
        textSize: "default",
        appearancePreferences: {
          version: 1,
          palette: "smartfire",
          lightTokens: { "--bg-sidebar": "#eef1f5", "--tooltip-bg": "#112233" },
        },
      });

      // OS is dark: light-only custom tokens must NOT touch <html>, preserving workspace CSS and
      // all 61 server-accepted tokens (such as --tooltip-bg) in dark mode.
      expect(html().style.getPropertyValue("--bg-sidebar")).toBe("");
      expect(html().style.getPropertyValue("--tooltip-bg")).toBe("");
      expect(html().style.getPropertyValue("--bg-sunken")).toBe("");

      // Flipping the OS to light immediately applies light's tokens without any React mount.
      media.matches = false;
      media.dispatchEvent(new Event("change"));
      expect(html().style.getPropertyValue("--bg-sidebar")).toBe("#eef1f5");
      expect(html().style.getPropertyValue("--tooltip-bg")).toBe("#112233");

      // Flipping back to dark removes them again.
      media.matches = true;
      media.dispatchEvent(new Event("change"));
      expect(html().style.getPropertyValue("--bg-sidebar")).toBe("");
      expect(html().style.getPropertyValue("--tooltip-bg")).toBe("");
      expect(html().style.getPropertyValue("--bg-sunken")).toBe("");
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("preserves :root:not([data-theme]) workspace CSS when baseTokenColours probes the active system theme", async () => {
    const media = Object.assign(new EventTarget(), {
      media: "(prefers-color-scheme: dark)",
      matches: false,
      onchange: null,
    });

    vi.stubGlobal("matchMedia", () => media);
    const style = document.createElement("style");

    style.id = "workspace-styles";
    style.textContent = ":root:not([data-theme]) { --bg-pane: #123456; }";
    document.head.append(style);

    try {
      const { applyAccountAppearance, baseTokenColours } = await load();

      applyAccountAppearance({
        theme: "system",
        textSize: "default",
        appearancePreferences: { version: 1, palette: "smartfire" },
      });

      const colours = baseTokenColours(["--bg-pane"]);

      expect(colours.light.get("--bg-pane")).toBe("#123456");
      expect(html().dataset.theme).toBeUndefined();
    } finally {
      style.remove();
      vi.unstubAllGlobals();
    }
  });

  it("derives companion cards against live workspace CSS ink on <html> and updates when styles change", async () => {
    const { applyAccountAppearance } = await load();
    const { applyWorkspaceStyles } = await import("./workspace-styles.ts");
    const { contrastRatio, oklchToRgb, parseOklch } = await import("./color.ts");

    try {
      applyWorkspaceStyles(":root { --text: #ffffff; }");
      applyAccountAppearance({
        theme: "light",
        textSize: "default",
        appearancePreferences: {
          version: 1,
          palette: "smartfire",
          lightTokens: { "--bg-pane": "#222222" },
        },
      });

      const sunken = parseOklch(html().style.getPropertyValue("--bg-sunken"));

      expect(sunken).not.toBeNull();

      if (sunken !== null) {
        expect(
          contrastRatio({ r: 255, g: 255, b: 255 }, oklchToRgb(sunken)),
        ).toBeGreaterThanOrEqual(4.5);
      }

      // Removing workspace white ink immediately re-derives light cards for Smartfire's dark text.
      applyWorkspaceStyles(null);
      const reverted = parseOklch(html().style.getPropertyValue("--bg-sunken"));

      expect(reverted?.l).toBeGreaterThan(0.8);
    } finally {
      applyWorkspaceStyles(null);
    }
  });

  it("applies explicit custom tokens before sampling aliased workspace tokens for derivation", async () => {
    const { applyAccountAppearance } = await load();
    const { applyWorkspaceStyles } = await import("./workspace-styles.ts");
    const { contrastRatio, oklchToRgb, parseOklch } = await import("./color.ts");

    try {
      applyWorkspaceStyles(":root { --text: var(--text-muted); --text-muted: #000000; }");
      applyAccountAppearance({
        theme: "light",
        textSize: "default",
        appearancePreferences: {
          version: 1,
          palette: "smartfire",
          lightTokens: { "--text-muted": "#ffffff", "--bg-pane": "#222222" },
        },
      });

      const sunken = parseOklch(html().style.getPropertyValue("--bg-sunken"));

      expect(sunken).not.toBeNull();

      if (sunken !== null) {
        expect(
          contrastRatio({ r: 255, g: 255, b: 255 }, oklchToRgb(sunken)),
        ).toBeGreaterThanOrEqual(4.5);
      }

      // Display-P3 workspace ink also drives dark card derivation instead of falling back to preset.
      applyWorkspaceStyles(":root { --text: color(display-p3 1 1 1); }");
      const p3Sunken = parseOklch(html().style.getPropertyValue("--bg-sunken"));

      expect(p3Sunken).not.toBeNull();

      if (p3Sunken !== null) {
        expect(
          contrastRatio({ r: 255, g: 255, b: 255 }, oklchToRgb(p3Sunken)),
        ).toBeGreaterThanOrEqual(4.5);
      }
    } finally {
      applyWorkspaceStyles(null);
    }
  });

  it("samples workspace --bg-sunken so runtime derived --text-faint stays legible on dark cards", async () => {
    const { applyAccountAppearance } = await load();
    const { applyWorkspaceStyles } = await import("./workspace-styles.ts");
    const { contrastRatio, oklchToRgb, parseOklch } = await import("./color.ts");

    try {
      applyWorkspaceStyles(":root { --bg-sunken: #666666; }");
      applyAccountAppearance({
        theme: "dark",
        textSize: "default",
        appearancePreferences: {
          version: 1,
          palette: "smartfire",
          darkTokens: { "--bg-raised": "#222222" },
        },
      });

      const faint = parseOklch(html().style.getPropertyValue("--text-faint"));

      expect(faint).not.toBeNull();

      if (faint !== null) {
        expect(
          contrastRatio(oklchToRgb(faint), { r: 0x66, g: 0x66, b: 0x66 }),
        ).toBeGreaterThanOrEqual(4.5);
      }
    } finally {
      applyWorkspaceStyles(null);
    }
  });

  it("keeps workspace --bg-sidebar in meta theme-color after resetting the last custom token", async () => {
    const lightMeta = document.createElement("meta");

    lightMeta.name = "theme-color";
    lightMeta.content = "#f1f4f6";
    lightMeta.dataset.scheme = "light";
    document.head.append(lightMeta);

    const { applyAccountAppearance } = await load();
    const { applyWorkspaceStyles } = await import("./workspace-styles.ts");

    try {
      applyWorkspaceStyles(":root { --bg-sidebar: #123456; }");
      applyAccountAppearance({
        theme: "light",
        textSize: "default",
        appearancePreferences: {
          version: 1,
          palette: "smartfire",
          lightTokens: { "--accent-solid": "#ff0000" },
        },
      });

      expect(lightMeta.content).toBe("#123456");

      applyAccountAppearance({
        theme: "light",
        textSize: "default",
        appearancePreferences: {
          version: 1,
          palette: "smartfire",
        },
      });

      expect(lightMeta.content).toBe("#123456");
    } finally {
      applyWorkspaceStyles(null);
      lightMeta.remove();
    }
  });
});
