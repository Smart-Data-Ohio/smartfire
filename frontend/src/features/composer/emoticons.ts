import { editMentions, type Mention, type MentionEdit, type MentionText } from "./mentions.ts";

interface EmoticonEntry {
  readonly raw: string;
  readonly emoji: string;
  /** Emoticons like `8)` and `B)` must not fire inside parentheticals like `(8)` or `(option B)`. */
  readonly avoidParenthetical?: boolean;
}

/**
 * Curated Slack-style ASCII emoticons, sorted longest-first so multi-character variants like `>:-(`
 * and `</3` match before shorter suffixes.
 */
export const EMOTICONS: readonly EmoticonEntry[] = [
  { raw: ">:-(", emoji: "😠" },
  { raw: ":'-(", emoji: "😢" },
  { raw: ">:(", emoji: "😠" },
  { raw: ":'(", emoji: "😢" },
  { raw: "</3", emoji: "💔" },
  { raw: ":-)", emoji: "🙂" },
  { raw: ":-D", emoji: "😄" },
  { raw: ":-(", emoji: "🙁" },
  { raw: ";-)", emoji: "😉" },
  { raw: ":-P", emoji: "😛" },
  { raw: ":-p", emoji: "😛" },
  { raw: ":-O", emoji: "😮" },
  { raw: ":-o", emoji: "😮" },
  { raw: ":-/", emoji: "😕" },
  { raw: ":-\\", emoji: "😕" },
  { raw: "B-)", emoji: "😎" },
  { raw: "8-)", emoji: "😎" },
  { raw: ":-S", emoji: "😖" },
  { raw: ":-s", emoji: "😖" },
  { raw: ":-|", emoji: "😐" },
  { raw: "o_O", emoji: "🤨" },
  { raw: "O_o", emoji: "🤨" },
  { raw: ":)", emoji: "🙂" },
  { raw: "(:", emoji: "🙂" },
  { raw: ":D", emoji: "😄" },
  { raw: ":(", emoji: "🙁" },
  { raw: ";)", emoji: "😉" },
  { raw: ":P", emoji: "😛" },
  { raw: ":p", emoji: "😛" },
  { raw: ":O", emoji: "😮" },
  { raw: ":o", emoji: "😮" },
  { raw: ":/", emoji: "😕" },
  { raw: ":\\", emoji: "😕" },
  { raw: "<3", emoji: "❤️" },
  { raw: "B)", emoji: "😎", avoidParenthetical: true },
  { raw: "8)", emoji: "😎", avoidParenthetical: true },
  { raw: ":S", emoji: "😖" },
  { raw: ":s", emoji: "😖" },
  { raw: ":|", emoji: "😐" },
  { raw: ":3", emoji: "😺" },
  { raw: "XD", emoji: "😆" },
  { raw: "xD", emoji: "😆" },
];

interface Span {
  readonly start: number;
  readonly end: number;
}

/** An emoticon the user reverted with Backspace so submitting the message won't convert it again. */
export interface SuppressedEmoticon {
  readonly start: number;
  readonly raw: string;
}

/** Recorded after a live conversion so an immediate Backspace restores the raw emoticon. */
export interface EmoticonUndo {
  readonly start: number;
  readonly end: number;
  readonly raw: string;
  readonly emoji: string;
  readonly trailing: string;
}

export interface LiveEmoticonResult {
  readonly draft: MentionText;
  readonly caret: number;
  readonly undo: EmoticonUndo;
}

export interface UndoEmoticonResult {
  readonly draft: MentionText;
  readonly caret: number;
  readonly suppressed: SuppressedEmoticon;
}

const FENCE_OPEN_RE = /^ {0,3}(`{3,}|~{3,})(.*)$/;

const URL_RE = /(?:https?:\/\/|mailto:)[^\s<>]+/gi;

const TRAILING_PUNCT_RE = /^[.!?,)\]"'”’]/;

function fencedCodeRanges(text: string): Span[] {
  const ranges: Span[] = [];
  let fence: { readonly char: string; readonly len: number; readonly start: number } | null = null;
  let lineStart = 0;

  while (lineStart <= text.length) {
    const newline = text.indexOf("\n", lineStart);
    const lineEnd = newline === -1 ? text.length : newline;
    const line = text.slice(lineStart, lineEnd);

    if (fence === null) {
      const match = FENCE_OPEN_RE.exec(line);
      const marker = match?.[1];
      const info = match?.[2] ?? "";

      if (marker !== undefined && !(marker.startsWith("`") && info.includes("`"))) {
        fence = { char: marker[0] ?? "`", len: marker.length, start: lineStart };
      }
    } else {
      const trimmed = line.replace(/^ {0,3}/, "");
      const closingChar = fence.char;
      let count = 0;

      while (trimmed[count] === closingChar) {
        count += 1;
      }

      if (count >= fence.len && /^[ \t]*$/.test(trimmed.slice(count))) {
        ranges.push({ start: fence.start, end: newline === -1 ? text.length : newline + 1 });
        fence = null;
      }
    }

    if (newline === -1) {
      break;
    }

    lineStart = newline + 1;
  }

  if (fence !== null) {
    ranges.push({ start: fence.start, end: text.length });
  }

  return ranges;
}

function insideAny(ranges: readonly Span[], start: number, end: number): boolean {
  return ranges.some((range) => range.start < end && start < range.end);
}

function inlineCodeRanges(
  text: string,
  fenced: readonly Span[],
  protectOpenBackticks: boolean,
): Span[] {
  const ranges: Span[] = [];
  let index = 0;

  while (index < text.length) {
    if (text[index] !== "`" || insideAny(fenced, index, index + 1)) {
      index += 1;
      continue;
    }

    const start = index;

    while (text[index] === "`") {
      index += 1;
    }

    const tickCount = index - start;
    let search = index;
    let closedAt = -1;

    while (search < text.length) {
      if (insideAny(fenced, search, search + 1)) {
        break;
      }

      if (text[search] !== "`") {
        search += 1;
        continue;
      }

      const runStart = search;

      while (text[search] === "`") {
        search += 1;
      }

      if (search - runStart === tickCount) {
        closedAt = search;
        break;
      }
    }

    if (closedAt !== -1) {
      ranges.push({ start, end: closedAt });
      index = closedAt;
    } else if (protectOpenBackticks) {
      const lineEnd = text.indexOf("\n", index);

      ranges.push({ start, end: lineEnd === -1 ? text.length : lineEnd });
    }
  }

  return ranges;
}

function linkDestinationRanges(text: string, code: readonly Span[]): Span[] {
  const ranges: Span[] = [];
  let index = 0;

  while (index < text.length - 1) {
    if (text[index] !== "]" || text[index + 1] !== "(" || insideAny(code, index, index + 2)) {
      index += 1;
      continue;
    }

    const start = index + 1;
    let cursor = start + 1;
    let depth = 1;

    if (text[cursor] === "<") {
      cursor += 1;

      while (cursor < text.length && text[cursor] !== ">" && text[cursor] !== "\n") {
        if (text[cursor] === "\\") {
          cursor += 2;
        } else {
          cursor += 1;
        }
      }

      if (text[cursor] === ">") {
        cursor += 1;
      }
    }

    while (cursor < text.length && depth > 0 && text[cursor] !== "\n") {
      const ch = text[cursor];

      if (ch === "\\") {
        cursor += 2;
        continue;
      }

      if (ch === "(") {
        depth += 1;
      } else if (ch === ")") {
        depth -= 1;
      }

      cursor += 1;
    }

    ranges.push({ start, end: cursor });
    index = cursor;
  }

  return ranges;
}

function urlRanges(text: string, code: readonly Span[]): Span[] {
  const ranges: Span[] = [];

  for (const match of text.matchAll(URL_RE)) {
    const start = match.index;
    const end = start + match[0].length;

    if (!insideAny(code, start, end)) {
      ranges.push({ start, end });
    }
  }

  return ranges;
}

function mentionRanges(text: string, mentions: readonly Mention[]): Span[] {
  const ranges: Span[] = [];
  let cursor = 0;

  for (const mention of mentions) {
    if (
      mention.start < cursor ||
      mention.text.length === 0 ||
      text.slice(mention.start, mention.start + mention.text.length) !== mention.text
    ) {
      continue;
    }

    const end = mention.start + mention.text.length;

    ranges.push({ start: mention.start, end });
    cursor = end;
  }

  return ranges;
}

function protectedRanges(
  text: string,
  mentions: readonly Mention[],
  protectOpenBackticks: boolean,
): readonly Span[] {
  const fenced = fencedCodeRanges(text);
  const inline = inlineCodeRanges(text, fenced, protectOpenBackticks);
  const code = [...fenced, ...inline];

  return [
    ...code,
    ...linkDestinationRanges(text, code),
    ...urlRanges(text, code),
    ...mentionRanges(text, mentions),
  ];
}

function hasUnclosedParenOnLine(text: string, beforeIndex: number): boolean {
  const lineStart = text.lastIndexOf("\n", beforeIndex - 1) + 1;
  let depth = 0;

  for (let index = lineStart; index < beforeIndex; index += 1) {
    if (text[index] === "(") {
      depth += 1;
    } else if (text[index] === ")" && depth > 0) {
      depth -= 1;
    }
  }

  return depth > 0;
}

function validLeftBoundary(text: string, start: number, entry: EmoticonEntry): boolean {
  if (start === 0) {
    return true;
  }

  const prev = text[start - 1] ?? "";

  if (entry.avoidParenthetical === true) {
    return /\s/.test(prev) && !hasUnclosedParenOnLine(text, start);
  }

  return /\s/.test(prev) || prev === "(";
}

function validRightBoundary(text: string, start: number, end: number): boolean {
  if (end === text.length) {
    return true;
  }

  const next = text[end] ?? "";

  if (/\s/.test(next)) {
    return true;
  }

  if (next === ")" && !hasUnclosedParenOnLine(text, start)) {
    return false;
  }

  return TRAILING_PUNCT_RE.test(next);
}

function isSuppressed(
  suppressed: readonly SuppressedEmoticon[],
  start: number,
  raw: string,
): boolean {
  return suppressed.some((entry) => entry.start === start && entry.raw === raw);
}

function matchEmoticonEndingAt(
  text: string,
  end: number,
  blocked: readonly Span[],
  suppressed: readonly SuppressedEmoticon[],
): { readonly start: number; readonly entry: EmoticonEntry } | null {
  for (const entry of EMOTICONS) {
    const start = end - entry.raw.length;

    if (start < 0 || text.slice(start, end) !== entry.raw) {
      continue;
    }

    if (
      !validLeftBoundary(text, start, entry) ||
      !validRightBoundary(text, start, end) ||
      insideAny(blocked, start, end) ||
      isSuppressed(suppressed, start, entry.raw)
    ) {
      continue;
    }

    return { start, entry };
  }

  return null;
}

/** Keeps Backspace-undone emoticons aligned across edits, dropping ones whose text changed. */
export function shiftSuppressedEmoticons(
  previousText: string,
  nextText: string,
  suppressed: readonly SuppressedEmoticon[],
  replaced?: MentionEdit,
): readonly SuppressedEmoticon[] {
  if (suppressed.length === 0) {
    return suppressed;
  }

  let start = replaced?.start ?? 0;
  let end = replaced?.end ?? previousText.length;

  if (replaced === undefined) {
    while (
      start < previousText.length &&
      start < nextText.length &&
      previousText[start] === nextText[start]
    ) {
      start += 1;
    }

    let nextEnd = nextText.length;

    while (end > start && nextEnd > start && previousText[end - 1] === nextText[nextEnd - 1]) {
      end -= 1;
      nextEnd -= 1;
    }
  }

  const delta = nextText.length - previousText.length;

  return suppressed.flatMap((entry) => {
    const entryEnd = entry.start + entry.raw.length;

    const nextStart =
      entryEnd <= start ? entry.start : entry.start >= end ? entry.start + delta : -1;

    if (nextStart < 0 || nextText.slice(nextStart, nextStart + entry.raw.length) !== entry.raw) {
      return [];
    }

    return [{ ...entry, start: nextStart }];
  });
}

/**
 * Live conversion on typing a single trailing space or newline: converts the emoticon immediately
 * before that whitespace, keeping tracked mention offsets intact and returning an undo handle.
 */
export function convertEmoticonOnInput(
  previousText: string,
  draft: MentionText,
  caret: number,
  suppressed: readonly SuppressedEmoticon[] = [],
): LiveEmoticonResult | null {
  if (
    caret < 2 ||
    draft.text.length !== previousText.length + 1 ||
    draft.text.slice(0, caret - 1) !== previousText.slice(0, caret - 1) ||
    draft.text.slice(caret) !== previousText.slice(caret - 1)
  ) {
    return null;
  }

  const trailing = draft.text[caret - 1];

  if (trailing !== " " && trailing !== "\n") {
    return null;
  }

  const tokenEnd = caret - 1;
  const blocked = protectedRanges(draft.text, draft.mentions, true);
  const found = matchEmoticonEndingAt(draft.text, tokenEnd, blocked, suppressed);

  if (found === null) {
    return null;
  }

  const { start, entry } = found;
  const nextText = draft.text.slice(0, start) + entry.emoji + draft.text.slice(tokenEnd);
  const nextDraft = editMentions(draft, nextText, { start, end: tokenEnd });
  const nextCaret = start + entry.emoji.length + trailing.length;

  return {
    draft: nextDraft,
    caret: nextCaret,
    undo: {
      start,
      end: nextCaret,
      raw: entry.raw,
      emoji: entry.emoji,
      trailing,
    },
  };
}

/** Reverts the immediately preceding live emoticon conversion when the user presses Backspace. */
export function undoEmoticonConversion(
  draft: MentionText,
  selectionStart: number,
  selectionEnd: number,
  undo: EmoticonUndo | null,
): UndoEmoticonResult | null {
  if (
    undo === null ||
    selectionStart !== selectionEnd ||
    selectionStart !== undo.end ||
    draft.text.slice(undo.start, undo.end) !== undo.emoji + undo.trailing
  ) {
    return null;
  }

  const restored = undo.raw + undo.trailing;
  const nextText = draft.text.slice(0, undo.start) + restored + draft.text.slice(undo.end);
  const nextDraft = editMentions(draft, nextText, { start: undo.start, end: undo.end });
  const caret = undo.start + restored.length;

  return {
    draft: nextDraft,
    caret,
    suppressed: { start: undo.start, raw: undo.raw },
  };
}

/**
 * Submit-time conversion for an emoticon at the end of a message with no trailing space
 * (for example `thanks :)` or `thanks :)!` sent with Enter), leaving suppressed and protected
 * spans untouched.
 */
export function convertTrailingEmoticon(
  draft: MentionText,
  suppressed: readonly SuppressedEmoticon[] = [],
): MentionText {
  const trimmed = draft.text.trimEnd();

  if (trimmed.length === 0) {
    return draft;
  }

  const blocked = protectedRanges(draft.text, draft.mentions, false);
  let end = trimmed.length;
  let found = matchEmoticonEndingAt(draft.text, end, blocked, suppressed);

  // Also allow trailing closing punctuation right after a final emoticon (`thanks :)!`, `(hi :))`).
  while (found === null && end > 0 && TRAILING_PUNCT_RE.test(trimmed[end - 1] ?? "")) {
    end -= 1;
    found = matchEmoticonEndingAt(draft.text, end, blocked, suppressed);
  }

  if (found === null) {
    return draft;
  }

  const { start, entry } = found;
  const nextText = draft.text.slice(0, start) + entry.emoji + draft.text.slice(end);

  return editMentions(draft, nextText, { start, end });
}
