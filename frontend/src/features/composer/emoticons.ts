import { editMentions, type Mention, type MentionEdit, type MentionText } from "./mentions.ts";

interface EmoticonEntry {
  readonly raw: string;
  readonly emoji: string;
  /** Emoticons like `8)` and `B)` must not fire inside parentheticals or list markers. */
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

const LIST_ITEM_PREFIX_RE = /^( {0,3})([-+*]|\d{1,9}[.)])([ \t]+)(.*)$/;

const BLOCK_BOUNDARY_RE = /^ {0,3}(?:#{1,6}(?:[ \t]|$)|(?:[-*_][ \t]*){3,}$)/;

const SETEXT_UNDERLINE_RE = /^ {0,3}(?:=+|-+)[ \t]*$/;

const LINE_QUOTE_PREFIX_RE = /^(?:[ \t]*>[ \t]*)*[ \t]*$/;

const REF_DEF_RE = /^\[(?:[^\]\\\n]|\\.)+\]:[ \t]*(.*)$/;

const URL_RE =
  /(?:https?:\/\/|mailto:)[^\s<>]+|(?:^|(?<=[\s*_~(]))www\.[\p{L}\p{M}\p{N}-]+(?:\.[\p{L}\p{M}\p{N}-]+)+[^\s<>]*/giu;

const TRAILING_PUNCT_RE = /^[.!?,)\]"'”’]/;

interface LinePrefix {
  readonly quoteDepth: number;
  readonly contentOffset: number;
  readonly rest: string;
}

function stripBlockquotePrefix(line: string, maxDepth = Number.POSITIVE_INFINITY): LinePrefix {
  let cursor = 0;
  let quoteDepth = 0;

  while (cursor < line.length && quoteDepth < maxDepth) {
    let spaces = 0;

    while (spaces < 3 && line[cursor + spaces] === " ") {
      spaces += 1;
    }

    if (line[cursor + spaces] !== ">") {
      break;
    }

    quoteDepth += 1;
    cursor += spaces + 1;

    if (line[cursor] === " " || line[cursor] === "\t") {
      cursor += 1;
    }
  }

  return { quoteDepth, contentOffset: cursor, rest: line.slice(cursor) };
}

function leadingColumns(text: string): number {
  let columns = 0;

  for (const ch of text) {
    if (ch === " ") {
      columns += 1;
    } else if (ch === "\t") {
      columns += 4 - (columns % 4);
    } else {
      break;
    }
  }

  return columns;
}

function columnsWidth(text: string, startColumn = 0): number {
  let columns = startColumn;

  for (const ch of text) {
    if (ch === "\t") {
      columns += 4 - (columns % 4);
    } else {
      columns += 1;
    }
  }

  return columns;
}

/** Strips `target` leading columns, preserving any partial tab remainder as spaces. */
function sliceFromColumn(text: string, target: number): string {
  let columns = 0;
  let index = 0;

  while (index < text.length && columns < target) {
    const ch = text[index];

    if (ch === " ") {
      columns += 1;
      index += 1;
    } else if (ch === "\t") {
      columns += 4 - (columns % 4);
      index += 1;
    } else {
      break;
    }
  }

  return columns > target ? " ".repeat(columns - target) + text.slice(index) : text.slice(index);
}

function matchFenceOpen(rest: string): { readonly char: string; readonly len: number } | null {
  const match = FENCE_OPEN_RE.exec(rest);
  const marker = match?.[1];
  const info = match?.[2] ?? "";

  if (marker === undefined || (marker.startsWith("`") && info.includes("`"))) {
    return null;
  }

  return { char: marker[0] ?? "`", len: marker.length };
}

function isClosingFence(rest: string, char: string, len: number): boolean {
  const trimmed = rest.replace(/^ {0,3}/, "");
  let count = 0;

  while (trimmed[count] === char) {
    count += 1;
  }

  return count >= len && /^[ \t]*$/.test(trimmed.slice(count));
}

function canStartListMarker(
  marker: string,
  afterMarker: string,
  inParagraph: boolean,
  poppedDelimiter: string | null,
): boolean {
  if (!inParagraph) {
    return true;
  }

  if (afterMarker.trim() === "") {
    return false;
  }

  if (!/^\d+[.)]$/.test(marker) || /^0*1[.)]$/.test(marker)) {
    return true;
  }

  return poppedDelimiter === marker.slice(-1);
}

/** Protects fenced code blocks (including inside blockquotes and list items) and 4-space/tab indented code blocks. */
function codeBlockRanges(text: string): Span[] {
  const ranges: Span[] = [];

  let fence: {
    readonly char: string;
    readonly len: number;
    readonly quoteDepth: number;
    readonly contentIndent: number;
    readonly start: number;
  } | null = null;

  let indented: {
    readonly quoteDepth: number;
    readonly minIndent: number;
    readonly start: number;
  } | null = null;

  let listStack: { readonly indent: number; readonly delimiter: string }[] = [];
  let canStartIndented = true;
  let inParagraph = false;
  let prevQuoteDepth = 0;
  let lineStart = 0;

  while (lineStart <= text.length) {
    const newline = text.indexOf("\n", lineStart);
    const lineEnd = newline === -1 ? text.length : newline;
    const nextLineStart = newline === -1 ? text.length : newline + 1;
    const line = text.slice(lineStart, lineEnd);

    if (fence !== null) {
      const quoted = stripBlockquotePrefix(line, fence.quoteDepth);

      if (quoted.quoteDepth < fence.quoteDepth) {
        ranges.push({ start: fence.start, end: lineStart });
        fence = null;
        listStack = [];
        canStartIndented = true;
        inParagraph = false;
      } else if (/^[ \t]*$/.test(quoted.rest)) {
        prevQuoteDepth = fence.quoteDepth;

        if (newline === -1) {
          break;
        }

        lineStart = nextLineStart;
        continue;
      } else if (fence.contentIndent > 0 && leadingColumns(quoted.rest) < fence.contentIndent) {
        ranges.push({ start: fence.start, end: lineStart });
        fence = null;
        canStartIndented = true;
        inParagraph = false;
      } else {
        const fenceLine =
          fence.contentIndent === 0
            ? quoted.rest
            : sliceFromColumn(quoted.rest, fence.contentIndent);

        if (isClosingFence(fenceLine, fence.char, fence.len)) {
          ranges.push({ start: fence.start, end: nextLineStart });
          fence = null;
          canStartIndented = true;
          inParagraph = false;
        }

        prevQuoteDepth = quoted.quoteDepth;

        if (newline === -1) {
          break;
        }

        lineStart = nextLineStart;
        continue;
      }
    }

    const { quoteDepth, rest } = stripBlockquotePrefix(line);

    if (quoteDepth !== prevQuoteDepth) {
      if (indented !== null && quoteDepth < indented.quoteDepth) {
        ranges.push({ start: indented.start, end: lineStart });
        indented = null;
      }

      listStack = [];
      canStartIndented = true;
      inParagraph = false;
    }

    if (/^[ \t]*$/.test(rest)) {
      canStartIndented = true;
      inParagraph = false;
      prevQuoteDepth = quoteDepth;

      if (newline === -1) {
        break;
      }

      lineStart = nextLineStart;
      continue;
    }

    const columns = leadingColumns(rest);

    if (indented !== null && quoteDepth === indented.quoteDepth && columns >= indented.minIndent) {
      prevQuoteDepth = quoteDepth;

      if (newline === -1) {
        break;
      }

      lineStart = nextLineStart;
      continue;
    }

    if (indented !== null) {
      ranges.push({ start: indented.start, end: lineStart });
      indented = null;
    }

    let poppedCount = 0;

    while (
      poppedCount < listStack.length &&
      columns < (listStack[listStack.length - 1 - poppedCount]?.indent ?? 0)
    ) {
      poppedCount += 1;
    }

    let poppedDelimiter: string | null =
      poppedCount > 0 ? (listStack[listStack.length - poppedCount]?.delimiter ?? null) : null;

    if (poppedCount > 0 && inParagraph) {
      const candidateIndent = listStack[listStack.length - 1 - poppedCount]?.indent ?? 0;

      const candidateInner = candidateIndent === 0 ? rest : sliceFromColumn(rest, candidateIndent);

      const candidateList = LIST_ITEM_PREFIX_RE.exec(candidateInner);

      const candidateStartsList =
        candidateList !== null &&
        canStartListMarker(candidateList[2] ?? "", candidateList[4] ?? "", true, poppedDelimiter);

      const interruptsParagraph =
        matchFenceOpen(candidateInner) !== null ||
        BLOCK_BOUNDARY_RE.test(candidateInner) ||
        candidateStartsList;

      if (!interruptsParagraph) {
        // Lazy paragraph continuation keeps the active list container open for later blocks.
        canStartIndented = false;
        prevQuoteDepth = quoteDepth;

        if (newline === -1) {
          break;
        }

        lineStart = nextLineStart;
        continue;
      }
    }

    for (let index = 0; index < poppedCount; index += 1) {
      listStack.pop();
    }

    let containerIndent = listStack[listStack.length - 1]?.indent ?? 0;
    let inner = containerIndent === 0 ? rest : sliceFromColumn(rest, containerIndent);
    let openedBlock = false;

    while (true) {
      if (canStartIndented && leadingColumns(inner) >= 4) {
        indented = { quoteDepth, minIndent: containerIndent + 4, start: lineStart };
        inParagraph = false;
        openedBlock = true;
        break;
      }

      const directFence = matchFenceOpen(inner);

      if (directFence !== null) {
        fence = { ...directFence, quoteDepth, contentIndent: containerIndent, start: lineStart };
        canStartIndented = true;
        inParagraph = false;
        openedBlock = true;
        break;
      }

      if (BLOCK_BOUNDARY_RE.test(inner)) {
        break;
      }

      const listMatch = LIST_ITEM_PREFIX_RE.exec(inner);

      if (listMatch === null) {
        break;
      }

      const lead = listMatch[1] ?? "";
      const marker = listMatch[2] ?? "";
      const spaces = listMatch[3] ?? "";
      const afterMarker = listMatch[4] ?? "";

      if (!canStartListMarker(marker, afterMarker, inParagraph, poppedDelimiter)) {
        break;
      }

      const markerEndCol = columnsWidth(lead + marker, containerIndent);
      const afterSpacesCol = columnsWidth(spaces, markerEndCol);
      const indentedAfterMarker = afterSpacesCol - markerEndCol >= 5;

      containerIndent =
        afterMarker === "" || indentedAfterMarker ? markerEndCol + 1 : afterSpacesCol;

      listStack.push({ indent: containerIndent, delimiter: marker.slice(-1) });
      poppedDelimiter = null;
      canStartIndented = true;
      inParagraph = false;

      inner = indentedAfterMarker
        ? " ".repeat(afterSpacesCol - containerIndent) + afterMarker
        : afterMarker;
    }

    if (!openedBlock) {
      if ((inParagraph && SETEXT_UNDERLINE_RE.test(inner)) || BLOCK_BOUNDARY_RE.test(inner)) {
        canStartIndented = true;
        inParagraph = false;
      } else {
        canStartIndented = false;
        inParagraph = true;
      }
    }

    prevQuoteDepth = quoteDepth;

    if (newline === -1) {
      break;
    }

    lineStart = nextLineStart;
  }

  if (fence !== null) {
    ranges.push({ start: fence.start, end: text.length });
  }

  if (indented !== null) {
    ranges.push({ start: indented.start, end: text.length });
  }

  return ranges;
}

function insideAny(ranges: readonly Span[], start: number, end: number): boolean {
  return ranges.some((range) => range.start < end && start < range.end);
}

function paragraphLimit(text: string, from: number, codeBlocks: readonly Span[]): number {
  let limit = text.length;

  for (const block of codeBlocks) {
    if (block.start >= from && block.start < limit) {
      limit = block.start;
    }
  }

  const blank = /\n[ \t]*\n/.exec(text.slice(from, limit));

  return blank === null ? limit : from + blank.index;
}

function inlineCodeRanges(
  text: string,
  codeBlocks: readonly Span[],
  protectOpenBackticks: boolean,
): Span[] {
  const ranges: Span[] = [];
  let index = 0;

  while (index < text.length) {
    if (text[index] !== "`" || insideAny(codeBlocks, index, index + 1)) {
      index += 1;
      continue;
    }

    const start = index;

    while (text[index] === "`") {
      index += 1;
    }

    const tickCount = index - start;
    const limit = paragraphLimit(text, index, codeBlocks);
    let search = index;
    let closedAt = -1;

    while (search < limit) {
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
      ranges.push({ start, end: limit });
    }
  }

  return ranges;
}

function destinationEnd(
  text: string,
  start: number,
  lineEnd: number,
  protectOpen: boolean,
): number {
  if (text[start] === "<") {
    let cursor = start + 1;

    while (cursor < lineEnd) {
      if (text[cursor] === "\\") {
        cursor += 2;
        continue;
      }

      if (text[cursor] === ">") {
        return cursor + 1;
      }

      cursor += 1;
    }

    return protectOpen ? lineEnd : start;
  }

  let cursor = start;

  while (cursor < lineEnd && !/\s/.test(text[cursor] ?? "")) {
    cursor += 1;
  }

  return cursor;
}

function stripReferenceDefPrefix(line: string) {
  let offset = 0;

  while (offset < line.length) {
    const slice = line.slice(offset);
    const quoted = stripBlockquotePrefix(slice);

    if (quoted.quoteDepth > 0) {
      offset += quoted.contentOffset;
      continue;
    }

    const listMatch = LIST_ITEM_PREFIX_RE.exec(slice);

    if (listMatch !== null) {
      offset +=
        (listMatch[1]?.length ?? 0) + (listMatch[2]?.length ?? 0) + (listMatch[3]?.length ?? 0);
      continue;
    }

    const spaces = /^[ \t]+/.exec(slice)?.[0].length ?? 0;

    if (spaces > 0) {
      offset += spaces;
    }

    break;
  }

  return { offset, rest: line.slice(offset) };
}

/** Protects CommonMark link reference definitions (`[label]: <dest>` / `[label]: dest`). */
function referenceDefinitionRanges(
  text: string,
  code: readonly Span[],
  protectOpen: boolean,
): Span[] {
  const ranges: Span[] = [];
  let lineStart = 0;

  while (lineStart <= text.length) {
    const newline = text.indexOf("\n", lineStart);
    const lineEnd = newline === -1 ? text.length : newline;
    const line = text.slice(lineStart, lineEnd);
    const { offset, rest } = stripReferenceDefPrefix(line);
    const bracketOffset = lineStart + offset;

    if (!insideAny(code, bracketOffset, bracketOffset + 1)) {
      const match = REF_DEF_RE.exec(rest);

      if (match !== null) {
        const tail = match[1] ?? "";
        const tailStart = bracketOffset + rest.length - tail.length;

        if (tail.length > 0) {
          const end = destinationEnd(text, tailStart, lineEnd, protectOpen);

          if (end > tailStart) {
            ranges.push({ start: tailStart, end });
          }
        } else if (newline !== -1) {
          const nextStart = newline + 1;
          const nextNewline = text.indexOf("\n", nextStart);
          const nextEnd = nextNewline === -1 ? text.length : nextNewline;
          const nextLine = text.slice(nextStart, nextEnd);
          const nextPrefix = stripReferenceDefPrefix(nextLine);
          const destStart = nextStart + nextPrefix.offset;
          const end = destinationEnd(text, destStart, nextEnd, protectOpen);

          if (end > destStart) {
            ranges.push({ start: destStart, end });
          }
        }
      }
    }

    if (newline === -1) {
      break;
    }

    lineStart = newline + 1;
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
  protectOpen: boolean,
): readonly Span[] {
  const blocks = codeBlockRanges(text);
  const inline = inlineCodeRanges(text, blocks, protectOpen);
  const code = [...blocks, ...inline];

  return [
    ...code,
    ...referenceDefinitionRanges(text, code, protectOpen),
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

function matchesPreviousListMarker(trimmed: string, raw: string): boolean {
  if (raw === "8)") {
    return /^\d+\)(?:\s|$)/.test(trimmed);
  }

  if (raw === "B)") {
    return /^[Aa]\)(?:\s|$)/.test(trimmed);
  }

  return false;
}

function continuesPreviousListItem(
  text: string,
  lineStart: number,
  markerIndent: number,
  quoteDepth: number,
  raw: string,
): boolean {
  let cursor = lineStart - 1;
  let blockFirstIndent: number | null = null;

  while (cursor > 0) {
    const prevStart = text.lastIndexOf("\n", cursor - 1) + 1;
    const line = text.slice(prevStart, cursor);
    const prefix = stripBlockquotePrefix(line);

    if (prefix.quoteDepth !== quoteDepth) {
      return false;
    }

    if (/^[ \t]*$/.test(prefix.rest)) {
      if (blockFirstIndent !== null && blockFirstIndent <= markerIndent) {
        return false;
      }

      blockFirstIndent = null;
      cursor = prevStart - 1;
      continue;
    }

    const indent = leadingColumns(prefix.rest);
    const trimmed = prefix.rest.trimStart();

    if (Math.abs(indent - markerIndent) <= 3 && matchesPreviousListMarker(trimmed, raw)) {
      return true;
    }

    if (
      indent <= markerIndent &&
      (BLOCK_BOUNDARY_RE.test(prefix.rest) || matchFenceOpen(prefix.rest) !== null)
    ) {
      return false;
    }

    blockFirstIndent = indent;
    cursor = prevStart - 1;
  }

  return false;
}

function isListMarker(text: string, start: number, end: number, raw: string): boolean {
  const lineStart = text.lastIndexOf("\n", start - 1) + 1;
  const before = text.slice(lineStart, start);

  if (!LINE_QUOTE_PREFIX_RE.test(before)) {
    return false;
  }

  const next = text[end];

  if (next === " " || next === "\t") {
    return true;
  }

  const prefix = stripBlockquotePrefix(before);

  return continuesPreviousListItem(
    text,
    lineStart,
    leadingColumns(prefix.rest),
    prefix.quoteDepth,
    raw,
  );
}

function validLeftBoundary(
  text: string,
  start: number,
  end: number,
  entry: EmoticonEntry,
): boolean {
  if (entry.avoidParenthetical === true) {
    if (isListMarker(text, start, end, entry.raw)) {
      return false;
    }

    if (start === 0) {
      return true;
    }

    const prev = text[start - 1] ?? "";

    return /\s/.test(prev) && !hasUnclosedParenOnLine(text, start);
  }

  if (start === 0) {
    return true;
  }

  const prev = text[start - 1] ?? "";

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
      !validLeftBoundary(text, start, end, entry) ||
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

function findEmoticonEndingNear(
  text: string,
  end: number,
  blocked: readonly Span[],
  suppressed: readonly SuppressedEmoticon[],
): { readonly start: number; readonly end: number; readonly entry: EmoticonEntry } | null {
  let cursor = end;
  let found = matchEmoticonEndingAt(text, cursor, blocked, suppressed);

  while (found === null && cursor > 0 && TRAILING_PUNCT_RE.test(text[cursor - 1] ?? "")) {
    cursor -= 1;
    found = matchEmoticonEndingAt(text, cursor, blocked, suppressed);
  }

  return found === null ? null : { start: found.start, end: cursor, entry: found.entry };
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
 * before that whitespace (including trailing punctuation like `thanks :)! `), keeping tracked
 * mention offsets intact and returning an undo handle.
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

  const triggerChar = draft.text[caret - 1];

  if (triggerChar !== " " && triggerChar !== "\n") {
    return null;
  }

  const tokenEnd = caret - 1;
  const blocked = protectedRanges(draft.text, draft.mentions, true);
  const found = findEmoticonEndingNear(draft.text, tokenEnd, blocked, suppressed);

  if (found === null) {
    return null;
  }

  const trailing = draft.text.slice(found.end, caret);

  const nextText =
    draft.text.slice(0, found.start) + found.entry.emoji + draft.text.slice(found.end);

  const nextDraft = editMentions(draft, nextText, { start: found.start, end: found.end });
  const nextCaret = found.start + found.entry.emoji.length + trailing.length;

  return {
    draft: nextDraft,
    caret: nextCaret,
    undo: {
      start: found.start,
      end: nextCaret,
      raw: found.entry.raw,
      emoji: found.entry.emoji,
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
 * Reverts a live emoticon conversion when a soft keyboard fires `deleteContentBackward` without a
 * physical `Backspace` keydown: the browser already deleted the final character of `undo.trailing`,
 * so restore `undo.raw + undo.trailing` (matching physical Backspace undo).
 */
export function undoEmoticonFromDeletedInput(
  previousText: string,
  draft: MentionText,
  caret: number,
  undo: EmoticonUndo | null,
): UndoEmoticonResult | null {
  if (
    undo === null ||
    previousText.slice(undo.start, undo.end) !== undo.emoji + undo.trailing ||
    caret !== undo.end - 1 ||
    draft.text !== previousText.slice(0, undo.end - 1) + previousText.slice(undo.end)
  ) {
    return null;
  }

  const restored = undo.raw + undo.trailing;
  const nextText = draft.text.slice(0, undo.start) + restored + draft.text.slice(undo.end - 1);
  const nextDraft = editMentions(draft, nextText, { start: undo.start, end: undo.end - 1 });
  const nextCaret = undo.start + restored.length;

  return {
    draft: nextDraft,
    caret: nextCaret,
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
  const found = findEmoticonEndingNear(draft.text, trimmed.length, blocked, suppressed);

  if (found === null) {
    return draft;
  }

  const nextText =
    draft.text.slice(0, found.start) + found.entry.emoji + draft.text.slice(found.end);

  return editMentions(draft, nextText, { start: found.start, end: found.end });
}
