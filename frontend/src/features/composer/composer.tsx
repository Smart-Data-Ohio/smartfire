import {
  type ClipboardEvent,
  type KeyboardEvent,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import type { GifItem } from "../../gen/GifItem.ts";
import type { GroupMentionNewThread } from "../../gen/GroupMentionNewThread.ts";
import type { SlashCommand } from "../../gen/SlashCommand.ts";
import type { SlashCommandResult } from "../../gen/SlashCommandResult.ts";
import type { Sticker } from "../../gen/Sticker.ts";
import { useAppearance } from "../../lib/appearance.ts";
import { EmojiImage } from "../../lib/emoji/emoji-image.tsx";
import {
  MOD,
  messageSendMode,
  newlineShortcutKeys,
  type ShortcutId,
  sendShortcutKeys,
  shortcutKeys,
} from "../../lib/shortcuts.ts";
import { uuid7 } from "../../lib/uuid7.ts";
import { store, useStore } from "../../store/store.ts";
import { composerActions } from "../../sync/composer-actions.ts";
import { gifActions } from "../../sync/gif-actions.ts";
import { ActionError } from "../../sync/run.ts";
import { actions } from "../../sync/runtime.ts";
import { Beam } from "../../ui/beam.tsx";
import { IconButton } from "../../ui/icon-button.tsx";
import type { IconName } from "../../ui/icons/icon.tsx";
import { Kbd } from "../../ui/kbd.tsx";
import { toast } from "../../ui/toast-store.ts";
import { LazyCreatePollDialog } from "../cards/lazy-create-poll-dialog.tsx";
import { NOTE_TO_SELF_PLACEHOLDER, roomIsNoteToSelf } from "../directs/note-to-self.ts";
import { startHuddleFromCommand } from "../huddle/slash-huddle.ts";
import { editLastOwnMessage } from "../messages/edit-last.ts";
import { stickerText } from "../messages/message-files.ts";
import { notePosted } from "../room/follow-posted.ts";
import { AttachmentTray } from "./attachments/attachment-tray.tsx";
import { DropOverlay, useDropTarget } from "./attachments/drop-zone.tsx";
import {
  fileOptions,
  MAX_FILES,
  pastedName,
  type TrayFile,
  useAttachments,
} from "./attachments/use-attachments.ts";
import { AutocompleteList } from "./autocomplete/autocomplete-list.tsx";
import { forgetCommands, loadCommands, selectable } from "./autocomplete/suggestions.ts";
import { applyCompletion, findTrigger } from "./autocomplete/trigger.ts";
import { handleAutocompleteKey, useAutocomplete } from "./autocomplete/use-autocomplete.ts";
import { CommandOptions } from "./command-options.tsx";
import {
  draftKey as conversationDraftKey,
  draftRevision,
  readDraft,
  readFieldsDraft,
  readMentionDraft,
  readSuppressedEmoticons,
  writeDraft,
  writeFieldsDraft,
} from "./draft.ts";
import { attachDriveFile, type DrivePick } from "./drive-picker.ts";
import { DrivePendingChips, DrivePicker } from "./drive-picker.tsx";
import { ComposerEmojiButton } from "./emoji-button.tsx";
import {
  convertEmoticonOnInput,
  convertTrailingEmoticon,
  type EmoticonUndo,
  type SuppressedEmoticon,
  shiftSuppressedEmoticons,
  undoEmoticonConversion,
  undoEmoticonFromDeletedInput,
} from "./emoticons.ts";
import { ComposerGifButton } from "./gif-picker.tsx";
import { insertLink, markerForChord, type TextEdit, toggleWrap } from "./markdown-keys.ts";
import { MentionTextarea } from "./mention-textarea.tsx";
import {
  completeMention,
  editMentions,
  formatMentions,
  hydrateMentions,
  type Mention,
  type MentionText,
  mentionMarkdown,
} from "./mentions.ts";
import { type PlusAction, PlusMenu } from "./plus-menu/plus-menu.tsx";
import { LazyPreviewPanel } from "./preview/lazy-preview-panel.tsx";
import { ReplyChip } from "./reply-chip.tsx";
import {
  cancelReply,
  cancelReplyAt,
  type ReplySnapshot,
  setReplyNotify,
  snapshotReply,
  trackSentReply,
  useReplyTarget,
} from "./reply-store.ts";
import { LazyCustomTimeDialog } from "./schedule/lazy-custom-time-dialog.tsx";
import { type SchedulePreset, sendAtLabel } from "./schedule/presets.ts";
import { ScheduledPopover } from "./schedule/scheduled-popover.tsx";
import { scheduled, useScheduled } from "./schedule/scheduled-store.ts";
import { SendButton } from "./schedule/send-button.tsx";
import {
  type CommandEntry,
  commandText,
  commandUsage,
  commandValues,
  entryOptions,
  entryText,
  entryValid,
  lineArguments,
  looksLikeCommand,
  type NameOf,
  parseEntry,
  routeSlash,
  serverProblems,
  slashName,
  startEntry,
  subcommandsOf,
  withProblems,
} from "./slash.ts";
import { ComposerStickerButton } from "./sticker-picker.tsx";
import { TypingIndicator, useAgentReplying } from "./typing-indicator.tsx";
import { hasGroupMention, useGroupMentionConfirmation } from "./use-group-mention-confirmation.tsx";
import { isTypedEmoticonInput, useMentionEdit, useTextareaInputMeta } from "./use-mention-edit.ts";
import "./composer.css";
import "./schedule/schedule.css";

/** What the composer hands over when it sends. */
export interface ComposerDraft {
  readonly markdown: string;
  /** A finished direct upload's signed id, or `null`. */
  readonly attachmentSignedId: string | null;
  /** Grouped uploaded files in tray order; empty for the legacy single-file slot. */
  readonly attachmentSignedIds: readonly string[];
  readonly attachmentSpoilers: readonly boolean[];
  /** Drive files pinned on the message. Empty when there are none. */
  readonly driveFileIds: readonly string[];
  /** A picked GIF's slug, when the submit is a GIF pick starting a thread. */
  readonly gifSlug?: string | undefined;
  /** The pending sticker a new thread's first reply carries, or `null`. */
  readonly stickerId: number | null;
}

export interface ComposerProps {
  readonly roomId: number;
  readonly newThread?: GroupMentionNewThread;
  /** Reply in this thread: drafts, typing and sends are per thread. */
  readonly threadId?: number | null;
  /**
   * Replaces the normal send (the outbox), e.g. the first reply that creates a thread. The
   * composer clears once it resolves and keeps the text if it rejects. Commands and scheduling
   * are off here (there's no thread to run them in yet).
   */
  readonly onSubmit?: (draft: ComposerDraft) => Promise<void>;
  /** Overrides "Message #general". */
  readonly placeholder?: string;
  /**
   * Where the draft is kept, when it isn't the conversation's own (see `draft.ts`), e.g. a new
   * thread's first reply, so it neither shows nor clears the room's draft.
   */
  readonly draftKey?: string;
  /** A submit is being checked or sent: what goes with it shouldn't change meanwhile. */
  readonly onHeldChange?: (held: boolean) => void;
}

/** What one submit took, read as the author submits: only this is sent and then cleared. */
interface Submission {
  readonly snapshot: ReplySnapshot;
  /** The draft as submitted (untrimmed, to compare with the composer's text later). */
  readonly text: string;
  readonly markdown: string;
  /** The stored draft's revision as submitted, shared across composer mounts (`draft.ts`). */
  readonly revision: number;
  readonly fileIds: ReadonlySet<string>;
  readonly driveFileIds: ReadonlySet<string>;
  readonly stickerId: number | null;
}

interface FormatButton {
  readonly id: ShortcutId;
  readonly icon: IconName;
  readonly label: string;
  readonly marker: string;
}

const FORMATS: readonly FormatButton[] = [
  { id: "bold", icon: "bold", label: "Bold", marker: "**" },
  { id: "italic", icon: "italic", label: "Italic", marker: "_" },
  { id: "strike", icon: "strikethrough", label: "Strikethrough", marker: "~~" },
  { id: "code", icon: "code", label: "Code", marker: "`" },
  { id: "link", icon: "link", label: "Link", marker: "link" },
];

interface ConversationName {
  /** `self`: your note-to-self. */
  readonly kind: "direct" | "room" | "self" | null;
  readonly name: string | null;
}

/** The conversation's name and kind, for the placeholder and the drop overlay. */
function useConversationName(roomId: number): ConversationName {
  const kind = useStore((state) => {
    const roomKind =
      state.rooms[roomId]?.detail?.room.kind ?? state.sidebar.rows[roomId]?.room.kind ?? null;

    if (roomKind === null) {
      return null;
    }

    if (roomIsNoteToSelf(state, roomId)) {
      return "self";
    }

    return roomKind === "direct" ? "direct" : "room";
  });

  const name = useStore(
    (state) =>
      state.rooms[roomId]?.detail?.displayName ?? state.sidebar.rows[roomId]?.displayName ?? null,
  );

  return { kind, name };
}

function placeholderFor({ kind, name }: ConversationName): string {
  if (kind === "self") {
    return NOTE_TO_SELF_PLACEHOLDER;
  }

  if (name === null) {
    return "Message";
  }

  return kind === "direct" ? `Message ${name}` : `Message #${name}`;
}

function dropLabelFor({ kind, name }: ConversationName, inThread: boolean): string {
  if (inThread) {
    return "They'll be shared in this thread.";
  }

  if (kind === "self") {
    return "They'll be kept here, just for you.";
  }

  if (name === null) {
    return "They'll be shared in this conversation.";
  }

  return kind === "direct" ? `They'll be shared with ${name}.` : `They'll be shared in #${name}.`;
}

/** A pasted URL over a selection makes a link; anything else pastes as usual (`null`). */
function linkOnPaste(edit: TextEdit, pasted: string): TextEdit | null {
  const url = pasted.trim();

  if (edit.start === edit.end || !/^https?:\/\/\S+$/.test(url)) {
    return null;
  }

  const label = edit.value.slice(edit.start, edit.end);
  const link = `[${label}](${url})`;
  const value = edit.value.slice(0, edit.start) + link + edit.value.slice(edit.end);
  const caret = edit.start + link.length;

  return { value, start: caret, end: caret };
}

/** A person's or channel's name from what this tab has loaded, for ids in a typed line. */
const loadedName: NameOf = (type, id) => {
  const state = store.getState();

  return type === "user"
    ? (state.users[id]?.name ?? null)
    : (state.sidebar.rows[id]?.displayName ?? null);
};

/** Sizes the textarea to its text; CSS caps it at half the viewport and scrolls beyond that. */
function fitHeight(textarea: HTMLTextAreaElement): void {
  textarea.style.height = "auto";
  textarea.style.height = `${textarea.scrollHeight}px`;
}

/** The commands that post what the author typed after them (`/remind` after its time). */
const POSTING_COMMANDS: ReadonlySet<string> = new Set(["me", "remind", "shrug"]);

export function Composer(props: ComposerProps) {
  const closed = usePostingRefusal(props.roomId);

  if (closed !== null) {
    return (
      <div className="composer">
        <p className="composer-closed" role="status">
          {closed}
        </p>
      </div>
    );
  }

  return <ComposerForm {...props} />;
}

/** Why the viewer can't post in this room (its posting mode), or `null` when they can. */
function usePostingRefusal(roomId: number): string | null {
  return useStore((state) => {
    const room = state.rooms[roomId]?.detail?.room ?? state.sidebar.rows[roomId]?.room;

    switch (room?.postingMode) {
      case "agent_only":
        return "Only agents can post in this channel.";
      case "admin_only":
        // Before the viewer's role is known, the server is left to refuse.
        return (state.me?.user.role ?? "administrator") === "administrator"
          ? null
          : "Only administrators can post in this channel.";
      case "human_only":
      case "normal":
      case undefined:
        return null;
    }
  });
}

/**
 * The Markdown composer grows with its text to half the viewport. It sends by button on mobile
 * and supports desktop shortcuts. It formats with the toolbar or the chords, completes `@` `:` `/`
 * `#`, runs slash commands, uploads files (button, ⌘U, paste, or a drop anywhere on its pane),
 * previews, and schedules. It keeps a per-conversation draft and tells the room you're typing.
 * While an agent replies here, its border carries the beam.
 */
function ComposerForm({
  roomId,
  threadId = null,
  newThread,
  onSubmit,
  placeholder: placeholderOverride,
  draftKey,
  onHeldChange,
}: ComposerProps) {
  const key = draftKey ?? conversationDraftKey(roomId, threadId);
  const creating = onSubmit !== undefined;
  /** A typed command's fields saved as this conversation's draft: their line, to open again. */
  const [savedFields] = useState(() => (readFieldsDraft(key) ? readDraft(key) : null));

  const [initialDraft] = useState<
    MentionText & { readonly suppressedEmoticons: readonly SuppressedEmoticon[] }
  >(() => {
    if (savedFields !== null) {
      return { text: "", mentions: [], suppressedEmoticons: [] };
    }

    const draft = readMentionDraft(key);
    const savedSuppressed = readSuppressedEmoticons(key);

    const hydrated =
      draft.mentions.length > 0
        ? draft
        : hydrateMentions(draft.text, (id) => store.getState().users[id]?.name);

    const suppressedEmoticons =
      hydrated.text === draft.text
        ? savedSuppressed
        : shiftSuppressedEmoticons(draft.text, hydrated.text, savedSuppressed);

    return { ...hydrated, suppressedEmoticons };
  });

  const { enterToSend, autoConvertEmoticons } = useAppearance();
  const sendMode = messageSendMode(enterToSend);
  const [text, setText] = useState(initialDraft.text);
  const [mentions, setMentions] = useState<readonly Mention[]>(initialDraft.mentions);

  const [suppressedEmoticons, setSuppressedEmoticons] = useState<readonly SuppressedEmoticon[]>(
    initialDraft.suppressedEmoticons,
  );

  const mentionsRef = useRef(initialDraft.mentions);
  const textRef = useRef(text);
  const emoticonUndoRef = useRef<EmoticonUndo | null>(null);

  const suppressedEmoticonsRef = useRef<readonly SuppressedEmoticon[]>(
    initialDraft.suppressedEmoticons,
  );

  /** Bumps on every edit and clear: a later outcome only puts back a draft nobody has touched. */
  const draftEdits = useRef(0);
  const [caret, setCaret] = useState(() => ({ start: text.length, end: text.length }));
  const [restore, setRestore] = useState<{ start: number; end: number } | null>(null);
  const [focused, setFocused] = useState(false);
  const [previewOpen, setPreviewOpen] = useState(false);
  const [waiting, setWaiting] = useState(false);
  const [customOpen, setCustomOpen] = useState(false);

  const threadStatus = useStore((state) =>
    threadId === null ? null : (state.threads[threadId]?.status ?? null),
  );

  const canPoll = !creating && (threadId === null || threadStatus === "active");
  const [poll, setPoll] = useState({ open: false, question: "" });
  const [running, setRunning] = useState(false);
  const submitting = useRef(false);
  const [scheduling, setScheduling] = useState(false);
  const schedulingRef = useRef(false);
  const [usage, setUsage] = useState<SlashCommand | null>(null);
  /** A typed command being filled in: its fields stand in for the text until it runs or Esc. */
  const [entry, setEntry] = useState<CommandEntry | null>(null);
  const [entryFocus, setEntryFocus] = useState(0);
  /** Fields opened by the author take the focus; fields put back from a saved draft don't. */
  const [entryAutoFocus, setEntryAutoFocus] = useState(true);
  /** Whether the entry's draft is written: not until a saved one has been opened again. */
  const entrySaving = useRef(savedFields === null);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const editInputMentions = useMentionEdit(textareaRef, { text, mentions });

  const groupConfirmation = useGroupMentionConfirmation({
    // Over the custom time picker, back to the picker.
    returnFocus: customOpen ? undefined : () => textareaRef.current,
    onLeft: () =>
      toast({
        title: "Your message wasn't sent",
        description: "It would notify many people, so it needs your OK. It's still in your draft.",
      }),
  });

  const askGroupMention = (
    markdown: string,
    mode: "Send" | "Schedule" = "Send",
    command: string | null = null,
  ) => groupConfirmation.request({ roomId, threadId, newThread, command }, markdown, mode);

  const held = running || groupConfirmation.checking || groupConfirmation.asking;

  useEffect(() => onHeldChange?.(held), [held, onHeldChange]);

  const consumeInputMeta = useTextareaInputMeta(textareaRef);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const conversation = useConversationName(roomId);
  const placeholder = placeholderOverride ?? placeholderFor(conversation);
  const agentReplying = useAgentReplying(roomId);
  const attachments = useAttachments(MAX_FILES);
  const [driveFiles, setDriveFiles] = useState<readonly DrivePick[]>([]);
  const [driveOpen, setDriveOpen] = useState(false);
  const [pendingSticker, setPendingSticker] = useState<Sticker | null>(null);
  const scheduledHere = useScheduled(roomId, threadId, !creating);

  const candidate =
    focused && entry === null && !groupConfirmation.checking
      ? findTrigger(text, caret.start, caret.end)
      : null;

  const trigger = mentions.some((mention) => mention.start === candidate?.start) ? null : candidate;

  const autocomplete = useAutocomplete(
    roomId,
    threadId,
    trigger,
    !creating,
    threadId !== null || creating,
  );

  const hasText = text.trim() !== "";
  const hasFiles = attachments.files.length > 0;
  const hasDrive = driveFiles.length > 0;
  const hasSticker = pendingSticker !== null;
  const typedReady = entry !== null && entryValid(entry);

  const canSend =
    (entry === null ? hasText || hasFiles || hasDrive || hasSticker : typedReady) &&
    !running &&
    !groupConfirmation.checking;

  // A new thread's submit holds the tray: files added now would not be in the request, and the
  // tray goes with the navigation that follows a created thread.
  const addingLocked = groupConfirmation.checking || (creating && running);
  const stickerLocked = groupConfirmation.checking || (creating && (waiting || running));
  // An inline reply (classic's Reply): a new thread's first message never carries one.
  const reply = useReplyTarget(creating ? null : key);

  const replyGone = useStore(
    (state) => reply !== null && state.messages[reply.messageId] === undefined,
  );

  const replySeq = reply?.seq ?? null;
  const seenReplySeq = useRef(replySeq);

  // The quoted message was deleted: there's nothing left to reply to.
  useEffect(() => {
    if (replyGone) {
      cancelReply(key);
    }
  }, [replyGone, key]);

  // A Reply picked on a message hands this composer the focus (as classic's does), but coming
  // back to a conversation with a reply already set doesn't.
  useEffect(() => {
    if (replySeq === null || replySeq === seenReplySeq.current) {
      return;
    }

    seenReplySeq.current = replySeq;
    textareaRef.current?.focus();
    requestAnimationFrame(() => textareaRef.current?.focus({ preventScroll: true }));
  }, [replySeq]);

  // Grow with the text; CSS caps it at half the viewport and scrolls beyond that. Only what
  // changes the textarea's content (or remounts it, `entry`) re-measures: the reflow is forced.
  useLayoutEffect(() => {
    const textarea = textareaRef.current;

    if (textarea === null) {
      return;
    }

    fitHeight(textarea);

    if (restore !== null) {
      textarea.setSelectionRange(restore.start, restore.end);
      setCaret(restore);
      setRestore(null);
    }
  }, [text, placeholder, entry, restore]);

  // A narrower or wider textarea wraps its text again, so it is measured again. Only a width
  // change counts: the height this sets resizes the textarea too.
  useLayoutEffect(() => {
    const textarea = textareaRef.current;

    if (textarea === null || typeof ResizeObserver === "undefined") {
      return;
    }

    let width: number | null = null;

    const observer = new ResizeObserver((entries) => {
      const next = entries.at(-1)?.contentRect.width ?? textarea.clientWidth;

      if (width !== null && next !== width) {
        fitHeight(textarea);
      }

      width = next;
    });

    observer.observe(textarea);

    return () => observer.disconnect();
  }, [entry]);

  // The text comes back when a typed command's fields close (sent, or Esc to plain text).
  const hadEntry = useRef(false);

  useLayoutEffect(() => {
    if (hadEntry.current && entry === null) {
      textareaRef.current?.focus();
    }

    hadEntry.current = entry !== null;
  }, [entry]);

  // A typed command's fields are the conversation's draft as long as they're open: their line,
  // marked as fields, so leaving the conversation or reloading opens them again.
  useEffect(() => {
    if (!entrySaving.current) {
      return;
    }

    writeDraft(
      key,
      entry === null ? textRef.current : entryText(entry),
      entry === null ? mentionsRef.current : [],
      entry === null ? suppressedEmoticonsRef.current : [],
    );
    writeFieldsDraft(key, entry !== null);
  }, [key, entry]);

  // A saved typed command opens as fields once the command list says it still has its options
  // (as text otherwise), unless the author has started something else meanwhile.
  useEffect(() => {
    if (savedFields === null || entrySaving.current) {
      return;
    }

    let live = true;

    loadCommands(roomId, threadId)
      .catch(() => [])
      .then((commands) => {
        if (!live) {
          return;
        }

        entrySaving.current = true;

        if (draftEdits.current !== 0) {
          return;
        }

        const route = routeSlash(savedFields, commands);

        if (route.kind === "command" && route.command.optionSchema !== null) {
          setEntryAutoFocus(false);
          setEntry(
            parseEntry(
              route.command,
              route.command.optionSchema,
              lineArguments(route.text),
              loadedName,
            ),
          );
        } else {
          // Its command is gone or takes plain text now: the line comes back as text.
          textRef.current = savedFields;
          mentionsRef.current = [];
          emoticonUndoRef.current = null;
          suppressedEmoticonsRef.current = [];
          setText(savedFields);
          setMentions([]);
          setSuppressedEmoticons([]);
          writeDraft(key, savedFields);
          writeFieldsDraft(key, false);
        }
      });

    return () => {
      live = false;
    };
  }, [savedFields, key, roomId, threadId]);

  // The usage line for a command being typed: `/remind <when> <text>`.
  const typedCommand = creating ? null : slashName(text);

  useEffect(() => {
    if (typedCommand === null) {
      setUsage(null);

      return;
    }

    let live = true;

    loadCommands(roomId, threadId).then(
      (commands) => {
        if (live) {
          setUsage(commands.find((command) => command.name === typedCommand) ?? null);
        }
      },
      () => undefined,
    );

    return () => {
      live = false;
    };
  }, [typedCommand, roomId, threadId]);

  /**
   * Focuses the text now and once more next frame: a menu item's select hands focus back to its
   * trigger right after its handler runs, and the composer should win that.
   */
  const focusInput = () => {
    textareaRef.current?.focus();
    requestAnimationFrame(() => textareaRef.current?.focus({ preventScroll: true }));
  };

  const update = (
    next: string,
    nextMentions: readonly Mention[] = editMentions(
      { text: textRef.current, mentions: mentionsRef.current },
      next,
    ).mentions,
    nextSuppressed: readonly SuppressedEmoticon[] = shiftSuppressedEmoticons(
      textRef.current,
      next,
      suppressedEmoticonsRef.current,
    ),
  ) => {
    draftEdits.current += 1;
    entrySaving.current = true;
    textRef.current = next;
    mentionsRef.current = nextMentions;
    suppressedEmoticonsRef.current = nextSuppressed;
    emoticonUndoRef.current = null;

    setText(next);
    setMentions(nextMentions);
    setSuppressedEmoticons(nextSuppressed);
    writeDraft(key, next, nextMentions, nextSuppressed);
    writeFieldsDraft(key, false);
    actions.setTyping(roomId, next.trim() !== "", threadId);
  };

  const serializeDraft = (
    currentText: string,
    currentMentions: readonly Mention[],
    currentSuppressed: readonly SuppressedEmoticon[],
  ): string => {
    const current = { text: currentText, mentions: currentMentions };

    const finalDraft = autoConvertEmoticons
      ? convertTrailingEmoticon(current, currentSuppressed)
      : current;

    return mentionMarkdown(finalDraft);
  };

  const apply = (edit: TextEdit) => {
    if (groupConfirmation.checking) return;
    const next = formatMentions({ text: textRef.current, mentions: mentionsRef.current }, edit);
    update(next.text, next.mentions);
    setRestore({ start: edit.start, end: edit.end });
    focusInput();
  };

  const currentEdit = (): TextEdit => {
    const textarea = textareaRef.current;

    return {
      value: text,
      start: textarea?.selectionStart ?? caret.start,
      end: textarea?.selectionEnd ?? caret.end,
    };
  };

  const format = (marker: string) => {
    const edit = currentEdit();

    apply(marker === "link" ? insertLink(edit) : toggleWrap(edit, marker));
  };

  /** Puts `snippet` at the caret, with a space before it when it would touch a word. */
  const insertAtCaret = (snippet: string) => {
    const edit = currentEdit();
    const before = edit.value.slice(0, edit.start);
    const space = before === "" || /\s$/.test(before) ? "" : " ";
    const value = before + space + snippet + edit.value.slice(edit.end);
    const at = edit.start + space.length + snippet.length;

    apply({ value, start: at, end: at });
  };

  const clear = () => {
    groupConfirmation.forget();
    draftEdits.current += 1;
    entrySaving.current = true;
    textRef.current = "";
    mentionsRef.current = [];
    emoticonUndoRef.current = null;
    suppressedEmoticonsRef.current = [];
    setText("");
    setMentions([]);
    setSuppressedEmoticons([]);
    writeDraft(key, "");
    writeFieldsDraft(key, false);
    setPreviewOpen(false);
    focusInput();
  };

  /**
   * Clears the draft only if it's still what was submitted; says whether it did. The revision
   * is shared across mounts, so a send landing after the author left, came back and typed
   * anew leaves the newer draft alone, where this composer's own text still matches.
   */
  const clearSubmitted = (submitted: string, revision: number): boolean => {
    if (textRef.current !== submitted || draftRevision(key) !== revision) {
      return false;
    }

    clear();

    return true;
  };

  const openPicker = () => {
    if (!addingLocked) fileInputRef.current?.click();
  };

  const addFiles = (files: readonly File[]) => {
    if (files.length === 0 || addingLocked) {
      return;
    }

    const overflow = attachments.add(files);

    if (overflow > 0) {
      toast({
        title: `A message holds up to ${MAX_FILES} files`,
        description: `${overflow === 1 ? "1 file wasn't" : `${overflow} files weren't`} added. Send these, then add the rest.`,
      });
    }

    focusInput();
  };

  const drop = useDropTarget(rootRef, addFiles, !addingLocked);

  /** Takes the room's window to the present, where a message from here lands. */
  const toPresent = () => {
    if (threadId === null && store.getState().timelines[roomId]?.after != null) {
      return actions.jumpToPresent(roomId);
    }

    return Promise.resolve();
  };

  /**
   * Posts the text and every submitted file as one message, with the reply the submit took
   * (`snapshot`, read before any await), as classic's text and uploads do. The chip goes with the
   * send; a send that fails puts it back (`trackSentReply`). Only what the submit took is
   * cleared: text typed or files added while it was out stay.
   */
  const deliver = async (
    markdown: string,
    files: readonly TrayFile[],
    snapshot: ReplySnapshot,
    submitted: string,
    drive: readonly DrivePick[],
    revision: number,
  ) => {
    if (submitting.current) return;
    submitting.current = true;
    setRunning(true);

    try {
      const latest = toPresent();

      // Sound broadcasts need the latest page; ordinary sends proceed while it loads.
      if (files.length === 0 && slashName(markdown.trim()) === "play") {
        await latest;
      } else {
        void latest;
      }

      const target = snapshot.target;

      const replying =
        target === null ? null : { messageId: target.messageId, notify: target.notify };

      const clientMessageId = uuid7(Date.now());
      const options = { ...fileOptions(files), threadId, reply: replying, clientMessageId };

      actions.send(
        roomId,
        markdown,
        drive.length === 0 ? options : { ...options, driveFileIds: drive.map((file) => file.id) },
      );

      groupConfirmation.forget();
      attachments.clearSent(files);
      clearSentDrive(drive);
      trackSentReply(key, snapshot, [clientMessageId]);
      clearSubmitted(submitted, revision);
    } finally {
      submitting.current = false;
      setRunning(false);
    }
  };

  /**
   * Sends a sticker at once as its own message, as Discord does, answering the reply the chip
   * holds. The draft keeps its text, files and reply chip for the next send: the sticker doesn't
   * take the reply (`trackSentReply`), so the text sent after it answers the same message.
   */
  const sendSticker = (sticker: Sticker) => {
    const target = currentReply().target;
    const clientMessageId = uuid7(Date.now());

    void toPresent();
    actions.send(roomId, "", {
      threadId,
      reply: target === null ? null : { messageId: target.messageId, notify: target.notify },
      clientMessageId,
      sticker: {
        kind: "available",
        id: sticker.id,
        name: sticker.name,
        imageUrl: sticker.imageUrl,
        stillUrl: sticker.stillUrl,
        animated: sticker.animated,
      },
    });
    focusInput();
  };

  /**
   * Sends a GIF at once as its own message, the draft's text going with it as the message text:
   * what was typed is the GIF's caption, so a landed send clears it (only the text it took; words
   * typed while it was out stay), and a failed one keeps the picker open on the text. A new
   * thread's first reply can carry a GIF too (`CreateMessage.gifSlug` works on thread openers),
   * so there the pick is the submit, tray files aside.
   */
  const sendGif = async (item: GifItem): Promise<void> => {
    const submitted = textRef.current;
    const revision = draftRevision(key);

    const markdown = serializeDraft(
      submitted,
      mentionsRef.current,
      suppressedEmoticonsRef.current,
    ).trimEnd();

    if (!(await askGroupMention(markdown))) return;

    // The draft stays until the GIF is posted: sending it meanwhile would post its text twice.
    if (submitting.current) return;
    submitting.current = true;
    setRunning(true);

    try {
      await deliverGif(item, markdown, submitted, revision);
    } finally {
      submitting.current = false;
      setRunning(false);
    }
  };

  const deliverGif = async (
    item: GifItem,
    markdown: string,
    submitted: string,
    revision: number,
  ): Promise<void> => {
    if (onSubmit !== undefined) {
      await onSubmit({
        markdown,
        attachmentSignedId: null,
        attachmentSignedIds: [],
        // The server counts the GIF as one file and wants one flag per file; a GIF is no spoiler.
        attachmentSpoilers: [false],
        driveFileIds: [],
        gifSlug: item.slug,
        // One GIF or one sticker per message: the GIF button is off while a sticker is pending.
        stickerId: null,
      });
      groupConfirmation.forget();
      clearSubmitted(submitted, revision);

      return;
    }

    void toPresent();

    const sent = await gifActions.send({
      roomId,
      threadId: threadId ?? undefined,
      slug: item.slug,
      clientMessageId: uuid7(Date.now()),
      markdownSource: markdown === "" ? undefined : markdown,
    });

    groupConfirmation.forget();

    // No pending row leads the list to a GIF (the server saved it whole): note it, as a
    // slash command's post is noted, and the list follows down to it.
    notePosted(threadId === null ? `room:${roomId}` : `thread:${threadId}`, sent.id);
    actions.setTyping(roomId, false, threadId);
    clearSubmitted(submitted, revision);
    focusInput();
  };

  const attachSticker = (sticker: Sticker) => {
    if (stickerLocked) {
      return;
    }

    setPendingSticker(sticker);
    focusInput();
  };

  const showResult = (
    result: SlashCommandResult,
    typed: string,
    revision: number,
    restoreTyped: () => void,
  ) => {
    // A command that ran consumes the draft and, as in classic, the reply with it (not one
    // picked while it ran).
    if (result.status !== "error") {
      cancelReplyAt(key, revision);
    }

    switch (result.status) {
      case "posted":
        // The server posted it with no pending row: go to it, as a send does.
        notePosted(threadId === null ? `room:${roomId}` : `thread:${threadId}`, result.messageId);
        void toPresent();

        if (result.notice !== null) {
          toast({ title: result.notice, tone: "success" });
        }

        return;
      case "ephemeral":
        toast({ title: result.message });

        return;
      case "error":
        restoreTyped();
        toast({ title: "That command didn't work", description: result.message, tone: "danger" });

        return;
      case "open_url":
        window.open(result.url, "_blank", "noopener");

        return;
      case "open_poll":
        if (canPoll) {
          setPoll({ open: true, question: typed.replace(/^\/poll\b\s*/i, "") });
        } else {
          toast({
            title: "This thread is closed",
            description: "Reopen it before creating a poll.",
          });
        }

        return;
      case "start_huddle":
        startHuddleFromCommand(result.roomId, result.roomName);
    }
  };

  /**
   * The server refused a typed command's values: the command list may be stale (an agent changed
   * the schema), so it's read again, and fields open on an older schema move to the new one with
   * what they held, the refusal's errors mapped onto them (on the alert where no field owns one).
   */
  const refreshSchema = async (
    name: string,
    fields: Readonly<Record<string, readonly string[]>>,
  ) => {
    forgetCommands(roomId, threadId);

    const commands = await loadCommands(roomId, threadId).catch(() => null);
    const fresh = commands?.find((command) => command.name === name);
    const schema = fresh?.optionSchema ?? null;

    if (fresh === undefined || schema === null) {
      return;
    }

    setEntry((open) => {
      if (
        open === null ||
        open.command.name !== name ||
        JSON.stringify(open.schema) === JSON.stringify(schema)
      ) {
        return open;
      }

      const moved = parseEntry(fresh, schema, lineArguments(entryText(open)), loadedName);

      return withProblems(moved, serverProblems(moved, fields));
    });
  };

  /**
   * Runs a typed command with its values. Fields with problems keep it open (showing them all);
   * a refusal puts the fields back, with a 422's errors on the fields they name, unless the author
   * has started something newer meanwhile (or `owned` is false: the composer already holds
   * something newer than the line this came from), when a toast says what happened instead.
   */
  const runEntry = async (
    current: CommandEntry,
    snapshot: ReplySnapshot = currentReply(),
    owned = true,
  ) => {
    if (!entryValid(current)) {
      if (owned) {
        setEntryAutoFocus(true);
        setEntry({ ...current, attempted: true });
        setEntryFocus((request) => request + 1);
      }

      return;
    }

    setRunning(true);
    actions.setTyping(roomId, false, threadId);
    setEntry(null);

    const edits = draftEdits.current;
    const line = commandText(current);

    const putBack = (restored: CommandEntry): boolean => {
      if (!owned || draftEdits.current !== edits) {
        return false;
      }

      setEntryAutoFocus(true);
      setEntry((newer) => newer ?? restored);
      setEntryFocus((request) => request + 1);

      return true;
    };

    const failed = (description: string) =>
      toast({ title: "That command didn't run", description, tone: "danger" });

    try {
      const result = await composerActions.runSlashCommand(
        roomId,
        line,
        threadId,
        commandValues(current),
      );

      showResult(result, line, snapshot.revision, () => putBack(current));
    } catch (error) {
      if (error instanceof ActionError && error.tag === "Validation") {
        const problems = serverProblems(current, error.fields);

        const named =
          problems.subcommand !== null ||
          problems.general.length > 0 ||
          Object.keys(problems.options).length > 0;

        if (
          !putBack(
            withProblems(current, named ? problems : { ...problems, general: [error.message] }),
          )
        ) {
          failed(error.message);
        }

        void refreshSchema(current.command.name, error.fields);

        return;
      }

      putBack(current);
      failed(error instanceof Error ? error.message : "Check your connection and try again.");
    } finally {
      setRunning(false);
    }
  };

  /** Opens a typed command's fields; one with nothing to fill runs at once. */
  const openEntry = (next: CommandEntry, snapshot: ReplySnapshot = currentReply()) => {
    if (subcommandsOf(next.schema) === null && entryOptions(next)?.length === 0) {
      void runEntry(next, snapshot);

      return;
    }

    setEntryAutoFocus(true);
    setEntry(next);
  };

  /** Esc: the fields become their plain-text line, to edit or send as typed. */
  const cancelEntry = () => {
    if (entry === null) {
      return;
    }

    const line = `${entryText(entry)} `;

    setEntry(null);
    update(line);
    setRestore({ start: line.length, end: line.length });
  };

  // The reply and the draft are read before the command-list lookup: a reply picked or text
  // typed during it is newer input.
  const runCommand = async (
    typed: string,
    snapshot: ReplySnapshot = currentReply(),
    submitted: string = text,
    revision: number = draftRevision(key),
  ) => {
    const picked = mentionsRef.current;
    const commands = await loadCommands(roomId, threadId).catch(() => []);
    const route = routeSlash(typed, commands);

    if (route.kind === "message") {
      if (!(await askGroupMention(route.markdown))) return;
    } else if (POSTING_COMMANDS.has(route.command.name)) {
      const typedAfter = route.text.replace(/^\/\S+\s*/, "");

      if (!(await askGroupMention(typedAfter, "Send", route.command.name))) return;
    }

    if (route.kind === "message") {
      await deliver(route.markdown, [], snapshot, submitted, [], revision);

      return;
    }

    // A typed command written out by hand (`/deploy run service:api`) runs when it's complete;
    // otherwise its fields open with what was written in them. Text typed while the command list
    // loaded is newer: the fields don't cover it, and a refusal doesn't put them back over it.
    if (route.command.optionSchema !== null) {
      const parsed = parseEntry(
        route.command,
        route.command.optionSchema,
        lineArguments(route.text),
        loadedName,
      );

      const cleared = clearSubmitted(submitted, revision);

      if (entryValid(parsed)) {
        await runEntry(parsed, snapshot, cleared);
      } else if (cleared) {
        openEntry(parsed, snapshot);
      }

      return;
    }

    setRunning(true);
    actions.setTyping(roomId, false, threadId);

    const cleared = clearSubmitted(submitted, revision);
    const edits = draftEdits.current;

    // A command that fails puts its text back, unless the author has started something newer.
    const restoreTyped = () => {
      if (cleared && draftEdits.current === edits) {
        const restored = hydrateMentions(
          typed,
          (id) =>
            picked.find((mention) => mention.token === `<@${id}>`)?.text.slice(1) ??
            store.getState().users[id]?.name,
        );

        update(restored.text, restored.mentions);
        setRestore({ start: restored.text.length, end: restored.text.length });
      }
    };

    try {
      const result = await composerActions.runSlashCommand(roomId, route.text, threadId);

      showResult(result, typed, snapshot.revision, restoreTyped);
    } catch (error) {
      restoreTyped();
      toast({
        title: "That command didn't run",
        description:
          error instanceof Error ? error.message : "Check your connection and try again.",
        tone: "danger",
      });
    } finally {
      setRunning(false);
    }
  };

  /** The reply a submit takes, read as the author submits; a new thread's never has one. */
  const currentReply = () => snapshotReply(creating ? null : key);

  /** What a send waiting on uploads took when Enter was pressed: it sends exactly that. */
  const waitingSubmission = useRef<Submission | null>(null);

  /** The submission's files still in the tray (one removed while it waited is dropped). */
  const submittedFiles = (submission: Submission) =>
    attachments.files.filter((entry) => submission.fileIds.has(entry.id));

  const submittedDrive = (submission: Submission) =>
    driveFiles.filter((file) => submission.driveFileIds.has(file.id));

  const clearSentDrive = (sent: readonly DrivePick[]) => {
    const ids = new Set(sent.map((file) => file.id));

    setDriveFiles((current) => current.filter((file) => !ids.has(file.id)));
  };

  const send = (pending?: Submission) => {
    if (entry !== null && pending === undefined) {
      if (!running) void runEntry(entry);

      return;
    }

    if (pending === undefined && !canSend) {
      return;
    }

    const submission: Submission = pending ?? {
      snapshot: currentReply(),
      text,
      markdown: serializeDraft(text, mentionsRef.current, suppressedEmoticonsRef.current),
      revision: draftRevision(key),
      fileIds: new Set(attachments.files.map((entry) => entry.id)),
      driveFileIds: new Set(driveFiles.map((file) => file.id)),
      stickerId: pendingSticker?.id ?? null,
    };

    const files = submittedFiles(submission);
    const drive = submittedDrive(submission);
    const markdown = submission.markdown.trimEnd();

    if (
      markdown === "" &&
      files.length === 0 &&
      drive.length === 0 &&
      submission.stickerId === null
    ) {
      waitingSubmission.current = null;
      setWaiting(false);

      return;
    }

    if (files.some((entry) => entry.snapshot.phase === "failed")) {
      waitingSubmission.current = null;
      setWaiting(false);
      toast({
        title: "A file didn't upload",
        description: "Retry it or remove it, then send.",
        tone: "danger",
      });

      return;
    }

    if (!files.every((entry) => entry.snapshot.phase === "done")) {
      waitingSubmission.current = submission;
      setWaiting(true);

      return;
    }

    waitingSubmission.current = null;
    setWaiting(false);

    // Asks for itself once it knows what it posts.
    const command =
      onSubmit === undefined &&
      files.length === 0 &&
      drive.length === 0 &&
      looksLikeCommand(markdown);

    const proceed = () => {
      actions.setTyping(roomId, false, threadId);

      if (onSubmit !== undefined) {
        // One request at a time: a second Enter while the first is out would post twice.
        if (submitting.current) {
          return;
        }

        submitting.current = true;
        setRunning(true);

        const uploaded = fileOptions(files);

        void onSubmit({
          markdown,
          attachmentSignedId: uploaded.attachmentSignedId ?? null,
          attachmentSignedIds: uploaded.attachmentSignedIds ?? [],
          attachmentSpoilers: uploaded.attachmentSpoilers ?? [],
          driveFileIds: drive.map((file) => file.id),
          stickerId: submission.stickerId,
        })
          .then(
            () => {
              groupConfirmation.forget();
              attachments.clearSent(files);
              clearSentDrive(drive);
              setPendingSticker(null);
              clearSubmitted(submission.text, submission.revision);
            },
            () => undefined,
          )
          .finally(() => {
            submitting.current = false;
            setRunning(false);
          });

        return;
      }

      if (command) {
        void runCommand(markdown, submission.snapshot, submission.text, submission.revision);

        return;
      }

      void deliver(
        markdown,
        files,
        submission.snapshot,
        submission.text,
        drive,
        submission.revision,
      );
    };

    if (command || !hasGroupMention(markdown)) {
      proceed();

      return;
    }

    void askGroupMention(markdown).then((confirmed) => {
      if (confirmed) proceed();
    });
  };

  // Enter while files upload: send as soon as the submitted ones are up (or stop if one fails).
  const sendRef = useRef(send);

  useLayoutEffect(() => {
    sendRef.current = send;
  });

  const waitingFor = waitingSubmission.current;

  const uploadsSettled =
    waitingFor === null ||
    submittedFiles(waitingFor).every(
      (entry) => entry.snapshot.phase === "done" || entry.snapshot.phase === "failed",
    );

  useEffect(() => {
    if (waiting && uploadsSettled) {
      sendRef.current(waitingSubmission.current ?? undefined);
    }
  }, [waiting, uploadsSettled]);

  /** Whether it was scheduled: `false` when the author said no to who it would notify. */
  const schedule = async (at: Date): Promise<boolean> => {
    // One request at a time: a second pick while the first is out would schedule it twice.
    if (schedulingRef.current) return false;
    schedulingRef.current = true;
    setScheduling(true);

    try {
      return await scheduleDraft(at);
    } finally {
      schedulingRef.current = false;
      setScheduling(false);
    }
  };

  const scheduleDraft = async (at: Date): Promise<boolean> => {
    const submitted = text;
    const revision = draftRevision(key);

    const markdown = serializeDraft(
      submitted,
      mentionsRef.current,
      suppressedEmoticonsRef.current,
    ).trimEnd();

    const taken = currentReply();
    const files = attachments.files;

    if (!attachments.ready) {
      return Promise.reject(new Error("Wait for the files to upload, or retry failed uploads."));
    }

    if (!(await askGroupMention(markdown, "Schedule"))) return false;

    return scheduled
      .create(roomId, {
        markdownSource: markdown,
        sendAt: at.toISOString(),
        threadId,
        // Classic's schedule menu keeps the draft's reply target too.
        replyToMessageId: taken.target?.messageId ?? null,
        attachmentSpoilers: files.map((entry) => entry.spoiler),
        attachmentSignedIds: files.flatMap((entry) =>
          entry.snapshot.signedId === null ? [] : [entry.snapshot.signedId],
        ),
      })
      .then(() => {
        groupConfirmation.forget();
        actions.setTyping(roomId, false, threadId);
        // The reply it took, not one picked while the request was out.
        cancelReplyAt(key, taken.revision);
        attachments.clearSent(files);
        clearSubmitted(submitted, revision);
        toast({
          title: `Scheduled for ${sendAtLabel(at, new Date()).replace(/^T/, "t")}`,
          tone: "success",
        });

        return true;
      });
  };

  const schedulePreset = (preset: SchedulePreset) => {
    schedule(preset.at).catch((error: Error) =>
      toast({ title: "Couldn't schedule it", description: error.message, tone: "danger" }),
    );
  };

  const pick = (index: number) => {
    const item = autocomplete.items[index];

    if (item === undefined || !selectable(item) || trigger === null || item.insert === null) {
      return;
    }

    if (item.kind === "command" && item.command.optionSchema !== null) {
      // The `/dep` typed so far goes: the command's fields take the text's place.
      update("");
      openEntry(startEntry(item.command, item.command.optionSchema));

      return;
    }

    if (item.kind === "command" && !item.command.takesArguments) {
      void runCommand(item.insert);

      return;
    }

    const current = { text, mentions: mentionsRef.current };

    if (item.kind === "mention") {
      const { draft, caret } = completeMention(current, trigger, item.user);

      update(draft.text, draft.mentions);
      setRestore({ start: caret, end: caret });

      return;
    }

    const completion = applyCompletion(text, trigger, item.insert);
    const shifted = editMentions(current, completion.value, trigger);

    update(completion.value, shifted.mentions);
    setRestore({ start: completion.caret, end: completion.caret });
  };

  const onKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.nativeEvent.isComposing) {
      return;
    }

    if (event.key === "Enter" && sendMode === "button") return;

    const plain = !event.metaKey && !event.ctrlKey && !event.altKey;

    // Read-only while it's checked: the keys that change it wait, and moving and copying don't.
    if (groupConfirmation.checking) {
      const chord = event.metaKey || event.ctrlKey;

      const edits =
        event.key === "Enter" ||
        event.key === "Escape" ||
        (chord &&
          (event.key.toLowerCase() === "u" || markerForChord(event.key, event.shiftKey) !== null));

      if (edits) {
        event.preventDefault();
        event.stopPropagation();
      }

      return;
    }

    if (event.key === "Backspace" && plain && !event.shiftKey) {
      const undone = undoEmoticonConversion(
        { text: textRef.current, mentions: mentionsRef.current },
        event.currentTarget.selectionStart,
        event.currentTarget.selectionEnd,
        emoticonUndoRef.current,
      );

      if (undone !== null) {
        event.preventDefault();

        const shifted = shiftSuppressedEmoticons(
          textRef.current,
          undone.draft.text,
          suppressedEmoticonsRef.current,
        );

        const nextSuppressed = [...shifted, undone.suppressed].sort(
          (left, right) => left.start - right.start,
        );

        update(undone.draft.text, undone.draft.mentions, nextSuppressed);
        setRestore({ start: undone.caret, end: undone.caret });
        setCaret({ start: undone.caret, end: undone.caret });

        return;
      }
    }

    if (handleAutocompleteKey(event, autocomplete, pick, sendMode)) return;

    if (event.key === "Escape" && previewOpen) {
      event.preventDefault();
      event.stopPropagation();
      setPreviewOpen(false);

      return;
    }

    if (event.key === "Escape" && reply !== null) {
      event.preventDefault();
      event.stopPropagation();
      cancelReply(key);

      return;
    }

    if (event.key === "Enter") {
      const shouldSend =
        sendMode === "enter"
          ? !event.shiftKey && !event.altKey
          : (event.metaKey || event.ctrlKey) && !event.altKey;

      if (shouldSend) {
        event.preventDefault();
        send();

        return;
      }
    }

    if (
      event.key === "ArrowUp" &&
      plain &&
      !event.shiftKey &&
      text === "" &&
      !hasFiles &&
      !hasDrive
    ) {
      if (editLastOwnMessage(roomId, threadId)) {
        event.preventDefault();
      }

      return;
    }

    // ⌘K is the switcher everywhere: never handled here.
    if (event.metaKey || event.ctrlKey) {
      if (!event.shiftKey && !event.altKey && event.key.toLowerCase() === "u") {
        event.preventDefault();
        openPicker();

        return;
      }

      const marker = markerForChord(event.key, event.shiftKey);

      if (marker !== null) {
        event.preventDefault();
        format(marker);
      }
    }
  };

  const onPaste = (event: ClipboardEvent<HTMLTextAreaElement>) => {
    const files = [...event.clipboardData.files];

    if (groupConfirmation.checking) {
      event.preventDefault();

      return;
    }

    if (files.length > 0) {
      event.preventDefault();

      if (!addingLocked) addFiles(files.map((file) => pastedName(file)));

      return;
    }

    const link = linkOnPaste(currentEdit(), event.clipboardData.getData("text/plain"));

    if (link !== null) {
      event.preventDefault();
      apply(link);
    }
  };

  const syncCaret = () => {
    const textarea = textareaRef.current;

    if (textarea !== null) {
      const undo = emoticonUndoRef.current;

      if (
        undo !== null &&
        (textarea.selectionStart !== undo.end || textarea.selectionEnd !== undo.end)
      ) {
        emoticonUndoRef.current = null;
      }

      setCaret({ start: textarea.selectionStart, end: textarea.selectionEnd });
    }
  };

  const scheduleBlocked = hasDrive
    ? "Google Drive files can't be scheduled"
    : !attachments.ready
      ? "Wait for the files to upload"
      : null;

  const plusActions: PlusAction[] = [
    {
      id: "upload",
      label: "Upload a file",
      icon: "paperclip",
      shortcut: shortcutKeys("upload"),
      disabled: addingLocked,
      onSelect: openPicker,
    },
    {
      id: "drive",
      label: "From Google Drive",
      icon: "file-text",
      onSelect: () => setDriveOpen(true),
    },
  ];

  if (!creating) {
    plusActions.push({
      id: "schedule",
      label: "Schedule message…",
      icon: "clock",
      disabled: !canSend || scheduling || scheduleBlocked !== null || entry !== null,
      onSelect: () => setCustomOpen(true),
    });
  }

  if (canPoll) {
    plusActions.push({
      id: "poll",
      label: "Create a poll",
      icon: "chart-bar",
      onSelect: () => setPoll({ open: true, question: "" }),
    });
  }

  plusActions.push({
    id: "preview",
    label: previewOpen ? "Hide preview" : "Preview message",
    icon: "eye",
    onSelect: () => {
      setPreviewOpen((open) => !open);
      focusInput();
    },
  });

  if (!creating) {
    plusActions.push({
      id: "command",
      label: "Run a command",
      icon: "square-slash",
      groupStart: true,
      disabled: hasText || entry !== null,
      onSelect: () => apply({ value: "/", start: 1, end: 1 }),
    });
  }

  plusActions.push({
    id: "mention",
    label: "Mention someone",
    icon: "at",
    groupStart: creating,
    onSelect: () => insertAtCaret("@"),
  });

  return (
    <div
      className="composer"
      ref={rootRef}
      data-holding={hasText || hasFiles || hasDrive || hasSticker || entry !== null || undefined}
    >
      <Beam active={agentReplying} radius={12}>
        <AutocompleteList autocomplete={autocomplete} onPick={pick} />
        <div className="composer-card" data-drop={drop.active || undefined}>
          {/* What a check is asking about is what gets sent. */}
          <div className="composer-held" inert={groupConfirmation.checking}>
            {reply === null ? null : (
              <ReplyChip
                target={reply}
                onNotifyChange={(notify) => setReplyNotify(key, notify)}
                onCancel={() => {
                  cancelReply(key);
                  focusInput();
                }}
              />
            )}
            <LazyPreviewPanel
              open={previewOpen}
              roomId={roomId}
              markdown={serializeDraft(text, mentions, suppressedEmoticons)}
              onClose={() => {
                setPreviewOpen(false);
                focusInput();
              }}
            />
            <AttachmentTray
              files={attachments.files}
              onRemove={attachments.remove}
              onRetry={attachments.retry}
              onToggleSpoiler={attachments.toggleSpoiler}
            />
            <DrivePendingChips
              files={driveFiles}
              onRemove={(id) =>
                setDriveFiles((current) => current.filter((file) => file.id !== id))
              }
            />
            {pendingSticker === null ? null : (
              <ul className="tray" aria-label="Attached sticker">
                <li
                  className="tray-chip"
                  data-kind="sticker"
                  aria-label={`${pendingSticker.name} sticker`}
                >
                  <span className="tray-thumb">
                    <EmojiImage
                      src={pendingSticker.imageUrl}
                      still={pendingSticker.stillUrl}
                      alt={stickerText(pendingSticker.name)}
                      draggable={false}
                    />
                  </span>
                  <IconButton
                    icon="x"
                    label={`Remove ${pendingSticker.name} sticker`}
                    disabled={stickerLocked}
                    size="sm"
                    className="tray-remove"
                    onClick={() => {
                      setPendingSticker(null);
                      focusInput();
                    }}
                  />
                </li>
              </ul>
            )}
          </div>
          <DrivePicker
            roomId={roomId}
            attachedFileIds={driveFiles.map((file) => file.id)}
            open={driveOpen}
            onOpenChange={setDriveOpen}
            onAttach={(file) => {
              setDriveFiles((current) => {
                const result = attachDriveFile(current, file);

                if (result.status === "full") toast({ title: "Up to 10 Drive files per message" });

                return result.files;
              });
            }}
          />
          {usage === null ? null : (
            <p className="composer-usage" aria-live="polite">
              <span className="composer-usage-line">{commandUsage(usage)}</span>
              <span className="composer-usage-text">{usage.description}</span>
            </p>
          )}
          {entry === null ? (
            <MentionTextarea
              ref={textareaRef}
              wrapperClassName="composer-input-field"
              className="composer-input"
              value={text}
              mentions={mentions}
              readOnly={groupConfirmation.checking}
              placeholder={placeholder}
              enterKeyHint={sendMode === "button" ? "enter" : undefined}
              aria-label={placeholder}
              aria-autocomplete="list"
              aria-controls={autocomplete.open ? autocomplete.listboxId : undefined}
              aria-activedescendant={
                autocomplete.open ? autocomplete.optionId(autocomplete.activeIndex) : undefined
              }
              rows={1}
              onChange={(event) => {
                const inputMeta = consumeInputMeta(event.nativeEvent);
                const previousText = textRef.current;

                const edited = editInputMentions(
                  { text: previousText, mentions: mentionsRef.current },
                  event.target.value,
                  event.target.selectionStart,
                );

                const shiftedSuppressed = shiftSuppressedEmoticons(
                  previousText,
                  edited.text,
                  suppressedEmoticonsRef.current,
                );

                const undone =
                  inputMeta.inputType === "deleteContentBackward" && !inputMeta.isComposing
                    ? undoEmoticonFromDeletedInput(
                        previousText,
                        edited,
                        event.target.selectionStart,
                        emoticonUndoRef.current,
                      )
                    : null;

                if (undone !== null) {
                  const restoredSuppressed = [
                    ...shiftSuppressedEmoticons(edited.text, undone.draft.text, shiftedSuppressed),
                    undone.suppressed,
                  ].sort((left, right) => left.start - right.start);

                  update(undone.draft.text, undone.draft.mentions, restoredSuppressed);
                  setRestore({ start: undone.caret, end: undone.caret });
                  setCaret({ start: undone.caret, end: undone.caret });

                  return;
                }

                const converted =
                  autoConvertEmoticons && isTypedEmoticonInput(inputMeta)
                    ? convertEmoticonOnInput(
                        previousText,
                        edited,
                        event.target.selectionStart,
                        shiftedSuppressed,
                      )
                    : null;

                if (converted !== null) {
                  const nextSuppressed = shiftSuppressedEmoticons(
                    edited.text,
                    converted.draft.text,
                    shiftedSuppressed,
                  );

                  update(converted.draft.text, converted.draft.mentions, nextSuppressed);
                  emoticonUndoRef.current = converted.undo;
                  setRestore({ start: converted.caret, end: converted.caret });
                  setCaret({ start: converted.caret, end: converted.caret });
                } else {
                  update(edited.text, edited.mentions, shiftedSuppressed);
                  setCaret({ start: event.target.selectionStart, end: event.target.selectionEnd });
                }
              }}
              onSelect={syncCaret}
              onKeyDown={onKeyDown}
              onPaste={onPaste}
              onFocus={() => setFocused(true)}
              onBlur={() => {
                setFocused(false);
                actions.setTyping(roomId, false, threadId);
              }}
            />
          ) : (
            <CommandOptions
              roomId={roomId}
              entry={entry}
              focusRequest={entryFocus}
              autoFocus={entryAutoFocus}
              sendMode={sendMode}
              onChange={(edit) => setEntry((current) => (current === null ? null : edit(current)))}
              onSubmit={() => send()}
              onCancel={cancelEntry}
            />
          )}
          <div className="composer-toolbar">
            <div className="composer-held composer-tools" inert={groupConfirmation.checking}>
              <PlusMenu actions={plusActions} />
              <span className="composer-divider" aria-hidden="true" />
              <div className="composer-formats" hidden={entry !== null}>
                {FORMATS.map((entry) => (
                  <IconButton
                    key={entry.id}
                    icon={entry.icon}
                    label={entry.label}
                    shortcut={shortcutKeys(entry.id)}
                    size="sm"
                    onMouseDown={(event) => event.preventDefault()}
                    onClick={() => format(entry.marker)}
                  />
                ))}
                <span className="composer-divider" aria-hidden="true" />
              </div>
              {entry === null ? (
                <>
                  <ComposerEmojiButton onInsert={insertAtCaret} />
                  <ComposerStickerButton
                    key={roomId}
                    onPick={creating ? attachSticker : sendSticker}
                    disabled={stickerLocked}
                  />
                  {/* The composer sends one GIF or one sticker per message: a pending sticker holds the GIF. */}
                  <ComposerGifButton
                    onPick={sendGif}
                    disabled={hasSticker || waiting || running || groupConfirmation.checking}
                  />
                  <IconButton
                    icon="at"
                    label="Mention someone"
                    size="sm"
                    className="composer-mention"
                    onMouseDown={(event) => event.preventDefault()}
                    onClick={() => insertAtCaret("@")}
                  />
                </>
              ) : null}
            </div>
            <span className="composer-spacer" />
            {sendMode === "button" ? null : (
              <span
                className="composer-hint"
                data-visible={hasText || undefined}
                aria-hidden="true"
              >
                {!enterToSend && (
                  <>
                    <Kbd keys={sendShortcutKeys(false)} /> send ·{" "}
                  </>
                )}
                <Kbd keys={newlineShortcutKeys(enterToSend)} /> new line
              </span>
            )}
            {creating ? null : <ScheduledPopover items={scheduledHere} />}
            <SendButton
              sendMode={sendMode}
              canSend={canSend}
              waiting={waiting || running || groupConfirmation.checking}
              onSend={() => send()}
              schedule={
                creating
                  ? null
                  : {
                      enabled:
                        scheduleBlocked === null &&
                        entry === null &&
                        !scheduling &&
                        !groupConfirmation.checking,
                      reason: entry === null ? scheduleBlocked : "Commands can't be scheduled",
                      onPreset: schedulePreset,
                      onCustom: () => setCustomOpen(true),
                    }
              }
            />
          </div>
        </div>
      </Beam>
      <TypingIndicator roomId={roomId} threadId={threadId} />
      <input
        ref={fileInputRef}
        type="file"
        multiple
        hidden
        tabIndex={-1}
        aria-hidden="true"
        onChange={(event) => {
          addFiles([...(event.target.files ?? [])]);
          event.target.value = "";
        }}
      />
      {groupConfirmation.dialog}
      <DropOverlay
        target={drop}
        label={dropLabelFor(conversation, threadId !== null || creating)}
      />
      {creating ? null : (
        <LazyCustomTimeDialog
          open={customOpen}
          onOpenChange={(open) => {
            if (!open) groupConfirmation.cancel();
            setCustomOpen(open);
          }}
          title="Schedule message"
          confirmLabel="Schedule"
          onConfirm={async (at) => {
            // Refusing keeps the picked time.
            if (!(await schedule(at))) throw new Error("It isn't scheduled yet.");
          }}
        />
      )}
      {canPoll ? (
        <LazyCreatePollDialog
          roomId={roomId}
          threadId={threadId}
          open={poll.open}
          initialQuestion={poll.question}
          onOpenChange={(open) => setPoll((current) => ({ ...current, open }))}
        />
      ) : null}
    </div>
  );
}

/** The modifier key's label, re-exported for the composer's tests and tooltips. */
export const COMPOSER_MOD = MOD;
