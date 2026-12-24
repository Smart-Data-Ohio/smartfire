/**
 * Text someone must read before it goes elsewhere, with what the other place wouldn't show them:
 * invisible characters, and Markdown that disappears once it's rendered.
 */

export interface TextPart {
  readonly text: string;
  /** `comment` is in the Markdown source only; `invisible` names a character that shows nothing. */
  readonly kind: "plain" | "comment" | "invisible";
}

/**
 * Format, control and other characters that show nothing. Tabs, line breaks and the joiners
 * inside an emoji are ordinary.
 */
const INVISIBLE =
  /(?<!\p{Emoji})\uFE0F|(?<!\p{Extended_Pictographic}|\p{Emoji_Modifier}|\uFE0F)\u200D|\u200D(?!\p{Extended_Pictographic})|(?!\u200D|\uFE0F|[\t\n\r])[\p{Default_Ignorable_Code_Point}\p{Cf}\p{Cc}\u2028\u2029\u2800]|\r(?!\n)/gu;

/** An HTML comment; one that never closes hides the rest. */
const COMMENT = /<!--[\s\S]*?(?:-->|$)/gu;

/** `[name]: address "title"` at the start of a line, which renders as nothing. */
const LINK_DEFINITION = /^ {0,3}\[[^\]\n]+\]:/mu;

function split(
  text: string,
  pattern: RegExp,
  kind: TextPart["kind"],
  show: (match: string) => string = (match) => match,
): TextPart[] {
  const parts: TextPart[] = [];
  let from = 0;

  for (const match of text.matchAll(pattern)) {
    if (match.index > from) {
      parts.push({ text: text.slice(from, match.index), kind: "plain" });
    }

    parts.push({ text: show(match[0]), kind });
    from = match.index + match[0].length;
  }

  if (from < text.length) {
    parts.push({ text: text.slice(from), kind: "plain" });
  }

  return parts;
}

/** "U+200B", an invisible character's code point. */
function codePointLabel(character: string): string {
  return `U+${(character.codePointAt(0) ?? 0).toString(16).toUpperCase().padStart(4, "0")}`;
}

/** The text in order, with each invisible character replaced by its code point. */
export function textParts(text: string): readonly TextPart[] {
  return split(text, COMMENT, "comment").flatMap((part) =>
    split(part.text, INVISIBLE, "invisible", codePointLabel).map((inner) =>
      inner.kind === "plain" ? { ...inner, kind: part.kind } : inner,
    ),
  );
}

/** What to warn about before the text, one sentence each. */
export function concealedNotes(text: string): readonly string[] {
  const invisible = text.match(INVISIBLE)?.length ?? 0;
  const notes: string[] = [];

  if (invisible > 0) {
    notes.push(
      invisible === 1
        ? "Contains 1 invisible character, marked below."
        : `Contains ${invisible.toLocaleString("en")} invisible characters, marked below.`,
    );
  }

  if (text.includes("<!--")) {
    notes.push("Contains a hidden comment, which won't show once it's posted.");
  }

  if (LINK_DEFINITION.test(text)) {
    notes.push("Contains a link definition, which won't show once it's posted.");
  }

  return notes;
}
