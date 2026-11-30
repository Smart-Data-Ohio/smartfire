import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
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

    // Customized tokens keep Ocean dark on their dark half.
    expect(html().style.getPropertyValue("--bg-pane")).toMatch(/^light-dark\(#ffffff, oklch\(/);
    expect(html().style.getPropertyValue("--text")).toMatch(/^light-dark\(#0d0d12, oklch\(/);
    // Unexposed companion tokens (mobile Settings cards, hover rows, unread names, active tab pill)
    // derive light values while keeping Ocean dark untouched on their dark halves.
    expect(html().style.getPropertyValue("--bg-sunken")).toMatch(
      /^light-dark\(color-mix\(.*\), oklch\(17\.0% /,
    );
    expect(html().style.getPropertyValue("--bg-hover")).toMatch(
      /^light-dark\(color-mix\(.*\), oklch\(27\.0% /,
    );
    expect(html().style.getPropertyValue("--text-strong")).toMatch(
      /^light-dark\(color-mix\(.*\), oklch\(100% 0 0\)\)$/,
    );
    expect(html().style.getPropertyValue("--accent-soft")).toMatch(
      /^light-dark\(color-mix\(.*\), oklch\(30\.0% /,
    );

    const lightMeta = document.querySelector<HTMLMetaElement>(
      'meta[name="theme-color"][data-scheme="light"]',
    );

    const darkMeta = document.querySelector<HTMLMetaElement>(
      'meta[name="theme-color"][data-scheme="dark"]',
    );

    expect(lightMeta?.content).toBe("#eef1f5");
    expect(darkMeta?.content).toBe("#0e181c");
  });

  it("applies independent lightTokens and darkTokens as matched light-dark pairs", () => {
    runBootScript({
      theme: "system",
      textSize: "default",
      appearancePreferences: {
        version: 1,
        palette: "smartfire",
        lightTokens: { "--bg-pane": "#ffffff", "--accent-solid": "#4353ff" },
        darkTokens: { "--bg-pane": "#10141c", "--accent-solid": "#7c8aff" },
      },
    });

    expect(html().style.getPropertyValue("--bg-pane")).toBe("light-dark(#ffffff, #10141c)");
    expect(html().style.getPropertyValue("--accent-solid")).toBe("light-dark(#4353ff, #7c8aff)");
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
});
