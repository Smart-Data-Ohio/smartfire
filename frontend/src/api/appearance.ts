/**
 * The account's personal appearance document, and the theme and text size in the shell's inline
 * boot JSON: both read before (or without) any `/api/v1` reply, so both are checked here.
 */
import { Option } from "effect";
import type { AppearancePreferences } from "../gen/AppearancePreferences.ts";
import type { TextSize } from "../gen/TextSize.ts";
import type { Theme } from "../gen/Theme.ts";
import {
  type Guarded,
  isBoolean,
  isJsonObject,
  isString,
  literal,
  parseJson,
  recordOf,
  struct,
} from "./json.ts";

const isPersonalAppearance = struct(
  { version: literal([1]) },
  {
    palette: literal(["smartfire", "graphite", "ocean", "forest", "ember", "rose"]),
    font: literal(["inter", "system", "atkinson", "serif", "mono"]),
    density: literal(["comfortable", "compact"]),
    motion: literal(["system", "reduce", "full"]),
    tokens: recordOf(isString),
    lightTokens: recordOf(isString),
    darkTokens: recordOf(isString),
    /** The workspace's welcome card, put away from Home; Settings and the guide bring it back. */
    welcome: literal(["dismissed"]),
    /** Whether plain Enter sends a message (true, default) or inserts a new line (false). */
    enterToSend: isBoolean,
    /** Whether typed emoticons like :) convert to emoji automatically (true, default). */
    autoConvertEmoticons: isBoolean,
  },
);

export type PersonalAppearance = Guarded<typeof isPersonalAppearance>;

/** Newer documents stay opaque until this client understands their version. */
export function personalAppearance(value: AppearancePreferences | null): PersonalAppearance | null {
  return isPersonalAppearance(value) ? value : null;
}

export const isTheme = literal(["system", "light", "dark"]);

export const isTextSize = literal([
  "smaller",
  "small",
  "default",
  "large",
  "larger",
  "extra_large",
  "largest",
]);

interface AccountBoot {
  theme?: Theme;
  textSize?: TextSize;
  appearancePreferences?: AppearancePreferences;
}

/**
 * The account's appearance from the inline boot JSON `text`: each field when it's one this client
 * knows (a text size from a newer build reads as `default`), nothing when the text isn't JSON.
 */
export function appearanceBoot(text: string): AccountBoot {
  const boot = Option.getOrNull(Option.filter(parseJson(text), isJsonObject));
  const account: AccountBoot = {};

  if (boot === null) return account;

  const { theme, textSize, appearancePreferences } = boot;

  if (isTheme(theme)) account.theme = theme;

  if (textSize !== undefined) account.textSize = isTextSize(textSize) ? textSize : "default";

  if (appearancePreferences !== undefined) account.appearancePreferences = appearancePreferences;

  return account;
}
