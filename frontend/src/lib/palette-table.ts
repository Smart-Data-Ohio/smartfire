import { STYLESHEET_BASE_COLOURS } from "./custom-palette.ts";
import { createCustomPaletteResolver } from "./custom-palette-resolver.ts";
import { PALETTES, paletteTokens } from "./palette.ts";

/** Where index.html's blocking script takes every palette's tokens (vite.config.ts fills it). */
export const PALETTE_TABLE_MARKER = "{/*palettes*/}";

/** Where index.html's blocking script takes Smartfire's own base (light, dark) token pairs. */
export const BASE_COLOURS_MARKER = "{/*baseColours*/}";

/** Where index.html's blocking script takes the shared custom-palette resolver function. */
export const RESOLVER_MARKER = "{/*customPaletteResolver*/}";

function escapeScriptJson(json: string): string {
  // Inside a <script>: no "<", so no "</script>" or "<!--".
  return json.replaceAll("<", "\\u003c");
}

function inlineResolverSource(): string {
  const source = createCustomPaletteResolver.toString();

  if (/<\/script|<!--/i.test(source)) {
    throw new Error("createCustomPaletteResolver contains a script-breaking HTML sequence");
  }

  return `(${source})`;
}

/**
 * `html` with each palette's tokens (Smartfire's own palette has none), Smartfire's base pairs and
 * the shared custom-palette resolver in place of the markers in its blocking script: the exact code
 * and values src/lib/appearance.ts runs when the SPA starts, so first paint and hydration match
 * token-for-token.
 */
export function inlinePaletteTable(html: string): string {
  if (!html.includes(PALETTE_TABLE_MARKER)) {
    throw new Error(`index.html has no ${PALETTE_TABLE_MARKER} marker for the palette table`);
  }

  const table = Object.fromEntries(
    PALETTES.flatMap((palette): [string, Record<string, string>][] =>
      palette.seed === null
        ? []
        : [[palette.value, Object.fromEntries(paletteTokens(palette.value))]],
    ),
  );

  let out = html.replace(PALETTE_TABLE_MARKER, () => escapeScriptJson(JSON.stringify(table)));

  if (out.includes(BASE_COLOURS_MARKER)) {
    out = out.replace(BASE_COLOURS_MARKER, () =>
      escapeScriptJson(JSON.stringify(Object.fromEntries(STYLESHEET_BASE_COLOURS))),
    );
  }

  if (out.includes(RESOLVER_MARKER)) {
    out = out.replace(RESOLVER_MARKER, () => inlineResolverSource());
  }

  return out;
}
