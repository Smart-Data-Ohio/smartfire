import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { inlinePaletteTable } from "./palette-table.ts";

const INDEX_HTML = inlinePaletteTable(readFileSync(resolve(process.cwd(), "index.html"), "utf8"));

const BOOT_SCRIPT = /<script>\s*([\s\S]*?)<\/script>/.exec(INDEX_HTML)?.[1] ?? "";

interface BootFixture {
  readonly theme: string;
  readonly textSize: string;
  readonly appearancePreferences?: {
    readonly version: number;
    readonly palette?: string;
    readonly tokens?: Readonly<Record<string, string>>;
    readonly lightTokens?: Readonly<Record<string, string>>;
    readonly darkTokens?: Readonly<Record<string, string>>;
  };
}

interface DeviceFixture {
  readonly palette?: string;
  readonly themeOverride?: string;
}

function runBootScript(boot: BootFixture, device?: DeviceFixture): void {
  if (device !== undefined) {
    localStorage.setItem("smartfire.appearance", JSON.stringify(device));
  }

  const lightMeta = document.createElement("meta");

  lightMeta.name = "theme-color";
  lightMeta.content = "#f1f4f6";
  lightMeta.media = "(prefers-color-scheme: light)";
  lightMeta.dataset.scheme = "light";

  const darkMeta = document.createElement("meta");

  darkMeta.name = "theme-color";
  darkMeta.content = "#141619";
  darkMeta.media = "(prefers-color-scheme: dark)";
  darkMeta.dataset.scheme = "dark";

  const bootEl = document.createElement("script");

  bootEl.id = "boot";
  bootEl.type = "application/json";
  bootEl.textContent = JSON.stringify(boot);
  document.head.append(lightMeta, darkMeta, bootEl);

  // Execute index.html's exact pre-paint initializer against the test DOM.
  new Function(BOOT_SCRIPT)();
}

const html = () => document.documentElement;

beforeEach(() => {
  localStorage.clear();
  document.head.innerHTML = "";
  html().removeAttribute("style");

  for (const key of Object.keys(html().dataset)) {
    delete html().dataset[key];
  }
});

afterEach(() => {
  localStorage.clear();
  document.head.innerHTML = "";
  html().removeAttribute("style");
});

describe("index.html pre-paint custom palette script", () => {
  it("scopes legacy ChronarPay light tokens to light so dark mobile never flashes dark-on-dark", () => {
    runBootScript({
      theme: "system",
      textSize: "default",
      appearancePreferences: {
        version: 1,
        palette: "ocean",
        tokens: {
          "--bg-app": "#eef1f5",
          "--bg-sidebar": "#eef1f5",
          "--bg-pane": "#ffffff",
          "--bg-selected": "#e8eaff",
          "--text": "#0d0d12",
          "--text-muted": "#596273",
          "--accent-solid": "#4353ff",
          "--accent": "#3442d9",
          "--border": "#d5dae2",
        },
      },
    });

    // Light active theme gets ChronarPay overrides + derived OKLCH companions.
    expect(html().style.getPropertyValue("--bg-pane")).toBe("#ffffff");
    expect(html().style.getPropertyValue("--text")).toBe("#0d0d12");
    expect(html().style.getPropertyValue("--bg-sunken")).toMatch(/^oklch\(95\.\d% /);
    expect(html().style.getPropertyValue("--bg-hover")).toMatch(/^oklch\(94\.\d% /);
    expect(html().style.getPropertyValue("--text-strong")).toMatch(/^oklch\(/);
    expect(html().style.getPropertyValue("--accent-soft")).toMatch(/^oklch\(9\d\.\d% /);

    const lightMeta = document.querySelector<HTMLMetaElement>(
      'meta[name="theme-color"][data-scheme="light"]',
    );

    const darkMeta = document.querySelector<HTMLMetaElement>(
      'meta[name="theme-color"][data-scheme="dark"]',
    );

    expect(lightMeta?.content).toBe("#eef1f5");
    expect(darkMeta?.content).toBe("#0e181c");
  });

  it("applies independent lightTokens and darkTokens only for the active theme", () => {
    runBootScript({
      theme: "light",
      textSize: "default",
      appearancePreferences: {
        version: 1,
        palette: "smartfire",
        lightTokens: { "--bg-pane": "#ffffff", "--accent-solid": "#4353ff" },
        darkTokens: { "--bg-pane": "#10141c", "--accent-solid": "#7c8aff" },
      },
    });

    expect(html().style.getPropertyValue("--bg-pane")).toBe("#ffffff");
    expect(html().style.getPropertyValue("--accent-solid")).toBe("#4353ff");

    document.head.innerHTML = "";
    html().removeAttribute("style");

    runBootScript({
      theme: "dark",
      textSize: "default",
      appearancePreferences: {
        version: 1,
        palette: "smartfire",
        lightTokens: { "--bg-pane": "#ffffff", "--accent-solid": "#4353ff" },
        darkTokens: { "--bg-pane": "#10141c", "--accent-solid": "#7c8aff" },
      },
    });

    expect(html().style.getPropertyValue("--bg-pane")).toBe("#10141c");
    expect(html().style.getPropertyValue("--accent-solid")).toBe("#7c8aff");
  });

  it("applies legacy accent-only tokens to both themes and skips account tokens under a device override", () => {
    runBootScript({
      theme: "system",
      textSize: "default",
      appearancePreferences: {
        version: 1,
        tokens: { "--accent-solid": "#c2410c" },
      },
    });

    expect(html().style.getPropertyValue("--accent-solid")).toBe("#c2410c");

    document.head.innerHTML = "";
    html().removeAttribute("style");

    runBootScript(
      {
        theme: "system",
        textSize: "default",
        appearancePreferences: {
          version: 1,
          lightTokens: { "--accent-solid": "#c2410c" },
        },
      },
      { palette: "ember" },
    );

    expect(html().style.getPropertyValue("--accent-solid")).toMatch(/^light-dark\(oklch/);
  });

  it("sets the exact same inline tokens and theme-color metas as appearance.ts on identical boot inputs", async () => {
    const inlineCustomProps = () => {
      const out: Record<string, string> = {};
      const style = html().style;

      for (let i = 0; i < style.length; i += 1) {
        const prop = style.item(i);

        if (prop.startsWith("--")) out[prop] = style.getPropertyValue(prop);
      }

      return out;
    };

    const metaContents = () => ({
      light: document.querySelector<HTMLMetaElement>(
        'meta[name="theme-color"][data-scheme="light"]',
      )?.content,
      dark: document.querySelector<HTMLMetaElement>('meta[name="theme-color"][data-scheme="dark"]')
        ?.content,
    });

    const resetDom = () => {
      localStorage.clear();
      document.head.innerHTML = "";
      html().removeAttribute("style");

      for (const key of Object.keys(html().dataset)) {
        delete html().dataset[key];
      }
    };

    const scenarios: readonly {
      readonly name: string;
      readonly osDark: boolean;
      readonly boot: BootFixture;
    }[] = [
      {
        name: "ChronarPay legacy on Ocean (light OS)",
        osDark: false,
        boot: {
          theme: "system",
          textSize: "default",
          appearancePreferences: {
            version: 1,
            palette: "ocean",
            tokens: {
              "--bg-app": "#eef1f5",
              "--bg-sidebar": "#eef1f5",
              "--bg-pane": "#ffffff",
              "--bg-selected": "#e8eaff",
              "--text": "#0d0d12",
              "--text-muted": "#596273",
              "--accent-solid": "#4353ff",
              "--accent": "#3442d9",
              "--border": "#d5dae2",
            },
          },
        },
      },
      {
        name: "ChronarPay legacy on Ocean (dark OS)",
        osDark: true,
        boot: {
          theme: "system",
          textSize: "default",
          appearancePreferences: {
            version: 1,
            palette: "ocean",
            tokens: {
              "--bg-app": "#eef1f5",
              "--bg-sidebar": "#eef1f5",
              "--bg-pane": "#ffffff",
              "--text": "#0d0d12",
            },
          },
        },
      },
      {
        name: "dark #666666 Messages pane on Smartfire",
        osDark: true,
        boot: {
          theme: "dark",
          textSize: "default",
          appearancePreferences: {
            version: 1,
            palette: "smartfire",
            darkTokens: { "--bg-pane": "#666666" },
          },
        },
      },
      {
        name: "transparent legacy pane with dark ink",
        osDark: false,
        boot: {
          theme: "light",
          textSize: "default",
          appearancePreferences: {
            version: 1,
            palette: "smartfire",
            tokens: { "--bg-pane": "#0000", "--text": "#111111" },
          },
        },
      },
    ];

    for (const scenario of scenarios) {
      vi.stubGlobal("matchMedia", (media: string) =>
        Object.assign(new EventTarget(), { media, matches: scenario.osDark, onchange: null }),
      );

      try {
        resetDom();
        runBootScript(scenario.boot);
        const fromBoot = inlineCustomProps();
        const bootMetas = metaContents();

        resetDom();
        const lightMeta = document.createElement("meta");

        lightMeta.name = "theme-color";
        lightMeta.content = "#f1f4f6";
        lightMeta.media = "(prefers-color-scheme: light)";
        lightMeta.dataset.scheme = "light";

        const darkMeta = document.createElement("meta");

        darkMeta.name = "theme-color";
        darkMeta.content = "#141619";
        darkMeta.media = "(prefers-color-scheme: dark)";
        darkMeta.dataset.scheme = "dark";

        const bootEl = document.createElement("script");

        bootEl.id = "boot";
        bootEl.type = "application/json";
        bootEl.textContent = JSON.stringify(scenario.boot);
        document.head.append(lightMeta, darkMeta, bootEl);

        vi.resetModules();
        const { restoreAppearance } = await import("./appearance.ts");

        restoreAppearance();
        expect(fromBoot, `${scenario.name} tokens`).toEqual(inlineCustomProps());
        expect(bootMetas, `${scenario.name} metas`).toEqual(metaContents());
      } finally {
        vi.unstubAllGlobals();
      }
    }
  });

  it("clears boot-applied light custom tokens when OS flips to dark before restoreAppearance hydrates", async () => {
    const media = Object.assign(new EventTarget(), {
      media: "(prefers-color-scheme: dark)",
      matches: false,
      onchange: null,
    });

    vi.stubGlobal("matchMedia", () => media);

    try {
      runBootScript({
        theme: "system",
        textSize: "default",
        appearancePreferences: {
          version: 1,
          palette: "smartfire",
          lightTokens: {
            "--bg-pane": "#ffffff",
            "--text": "#0d0d12",
            "--tooltip-bg": "#112233",
          },
        },
      });

      expect(html().style.getPropertyValue("--tooltip-bg")).toBe("#112233");
      expect(html().style.getPropertyValue("--text-strong")).not.toBe("");

      // OS flips to dark between first paint and SPA hydration.
      media.matches = true;

      vi.resetModules();
      const { restoreAppearance } = await import("./appearance.ts");

      restoreAppearance();

      expect(html().style.getPropertyValue("--tooltip-bg")).toBe("");
      expect(html().style.getPropertyValue("--text-strong")).toBe("");
      expect(html().style.getPropertyValue("--bg-pane")).toBe("");
      expect(html().style.getPropertyValue("--bg-sunken")).toBe("");
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
