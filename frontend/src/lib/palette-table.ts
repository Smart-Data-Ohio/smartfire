import { oklchToRgb, parseOklch } from "./color.ts";
import { STYLESHEET_BASE_COLOURS, toHex } from "./custom-palette.ts";
import { PALETTES, paletteTokens } from "./palette.ts";

/** Where index.html's blocking script takes every palette's tokens (vite.config.ts fills it). */
export const PALETTE_TABLE_MARKER = "{/*palettes*/}";

/** Where index.html's blocking script takes Smartfire's own base (light, dark) token pairs. */
export const BASE_COLOURS_MARKER = "{/*baseColours*/}";

/** Where index.html's blocking script takes each palette's (light, dark) sidebar hex for theme-color. */
export const SIDEBAR_HEX_MARKER = "{/*sidebarHex*/}";

const LIGHT_DARK = /^light-dark\((oklch\([^)]*\)), (oklch\([^)]*\))\)$/;

function escapeScriptJson(json: string): string {
  // Inside a <script>: no "<", so no "</script>" or "<!--".
  return json.replaceAll("<", "\\u003c");
}

function sidebarHexTable(): Record<string, readonly [string, string]> {
  const defaultPair = STYLESHEET_BASE_COLOURS.get("--bg-sidebar") ?? [
    "oklch(96.5% 0.004 250)",
    "oklch(20% 0.007 260)",
  ];

  const toHexFromOklch = (raw: string) => {
    const parsed = parseOklch(raw);

    return parsed === null ? "#ffffff" : toHex(oklchToRgb(parsed));
  };

  return Object.fromEntries(
    PALETTES.map((palette) => {
      const token = paletteTokens(palette.value).get("--bg-sidebar");
      const match = token === undefined ? null : LIGHT_DARK.exec(token);
      const [light, dark] = match === null ? defaultPair : [match[1] ?? "", match[2] ?? ""];

      return [palette.value, [toHexFromOklch(light), toHexFromOklch(dark)] as const];
    }),
  );
}

/**
 * `html` with each palette's tokens (Smartfire's own palette has none), Smartfire's base pairs and
 * each palette's sidebar hexes in place of the markers in its blocking script: the very values
 * src/lib/appearance.ts sets when the SPA starts, so the first paint and the hydrated page match.
 */
export function inlinePaletteTable(html: string): string {
  if (!html.includes(PALETTE_TABLE_MARKER)) {
    throw new Error(`index.html has no ${PALETTE_TABLE_MARKER} marker for the palette table`);
  }

  const table = Object.fromEntries(
    PALETTES.filter((palette) => palette.seed !== null).map((palette) => [
      palette.value,
      Object.fromEntries(paletteTokens(palette.value)),
    ]),
  );

  let out = html.replace(PALETTE_TABLE_MARKER, () => escapeScriptJson(JSON.stringify(table)));

  if (out.includes(BASE_COLOURS_MARKER)) {
    out = out.replace(BASE_COLOURS_MARKER, () =>
      escapeScriptJson(JSON.stringify(Object.fromEntries(STYLESHEET_BASE_COLOURS))),
    );
  }

  if (out.includes(SIDEBAR_HEX_MARKER)) {
    out = out.replace(SIDEBAR_HEX_MARKER, () =>
      escapeScriptJson(JSON.stringify(sidebarHexTable())),
    );
  }

  return out;
}
