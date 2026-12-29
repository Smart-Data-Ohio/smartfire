import { useEffect, useRef, useState } from "react";
import type { GroupMentionCheck } from "../../gen/GroupMentionCheck.ts";
import type { GroupMentionNewThread } from "../../gen/GroupMentionNewThread.ts";
import { composerActions } from "../../sync/composer-actions.ts";
import { Button } from "../../ui/button.tsx";
import { Dialog } from "../../ui/dialog.tsx";

type Mode = "Send" | "Schedule";

/** The conversation a message is about to go to. */
export interface GroupMentionTarget {
  readonly roomId: number;
  readonly threadId: number | null;
  readonly newThread?: GroupMentionNewThread | undefined;
  /** What an edit starts from: it asks only about a group word it adds. */
  readonly previous?: string;
  /** The slash command the text is typed after: the server works out what it posts from that. */
  readonly command?: string | null;
  /** The scheduled message asked about: a yes to one isn't a yes to another that says the same. */
  readonly scheduledId?: number;
}

interface Pending {
  readonly title: string;
  readonly mode: Mode;
  readonly finish: (confirmed: boolean) => void;
}

function confirmationTitle({ kinds, count }: GroupMentionCheck): string {
  const agent = (kind: string) => kind === "agents" || kind === "myagents";
  const audience = !kinds.some(agent) ? "people" : kinds.every(agent) ? "agents" : "recipients";

  return count === null ? `Notify ${audience}?` : `Notify ${count} ${audience}?`;
}

const CHECK_TIMEOUT_MS = 3000;

const GROUP_WORD = /(?<![\w\\@])@(channel|here|everyone|agents|humans|myagents)\b/;

/** A reminder's text can start right after its time (`tomorrow@here`), so any one may count. */
const REMINDER_GROUP_WORD = /@(channel|here|everyone|agents|humans|myagents)\b/;

function fallbackTitle(source: string, command: string | null | undefined): string {
  const pattern = command === "remind" ? REMINDER_GROUP_WORD : GROUP_WORD;
  const kinds: Array<string> = [];

  for (const match of source.matchAll(new RegExp(pattern.source, "g"))) {
    if (match[1] !== undefined) kinds.push(match[1]);
  }

  return kinds.length === 0
    ? "Notify recipients?"
    : confirmationTitle({ kinds, count: null, confirm: true });
}

/** Only a lexical prefilter: the server owns Markdown parsing and the notification threshold. */
export const hasGroupMention = (source: string): boolean => GROUP_WORD.test(source);

interface GroupMentionConfirmationOptions {
  /** Where focus goes when the question closes. */
  readonly returnFocus?: (() => HTMLElement | null) | undefined;
  /** The message would have asked, but its author had already left the page. */
  readonly onLeft?: () => void;
  /** The dialog this asks for: closing it takes back what it was about to send. */
  readonly open?: boolean;
}

/** Asks before a message notifies many people at once. */
export function useGroupMentionConfirmation({
  returnFocus,
  onLeft,
  open,
}: GroupMentionConfirmationOptions = {}) {
  const [pending, setPending] = useState<Pending | null>(null);
  const [checking, setChecking] = useState(false);
  const pendingRef = useRef<Pending | null>(null);
  const busy = useRef(false);
  const mounted = useRef(true);
  // Which request the check is for: a cancelled one's answer is dropped.
  const attempt = useRef(0);
  /** Ends the wait for a check that's out. */
  const abandon = useRef<(() => void) | null>(null);
  // What the author agreed to, so retrying a failed send doesn't ask twice.
  const approved = useRef<string | null>(null);

  const settle = (confirmed: boolean) => {
    const taken = pendingRef.current;

    if (taken === null) return;
    pendingRef.current = null;
    busy.current = false;
    setPending(null);
    taken.finish(confirmed);
  };

  const settleRef = useRef(settle);

  useEffect(() => {
    settleRef.current = settle;
  });

  useEffect(() => {
    mounted.current = true;

    return () => {
      mounted.current = false;
      settleRef.current(false);
    };
  }, []);

  /** Takes back whatever is being checked or asked about. */
  const cancel = () => {
    if (!busy.current) return;
    attempt.current += 1;
    busy.current = false;
    setChecking(false);
    abandon.current?.();
    settle(false);
  };

  const cancelRef = useRef(cancel);

  useEffect(() => {
    cancelRef.current = cancel;
  });

  useEffect(() => {
    if (open === undefined) return undefined;

    if (!open) cancelRef.current();

    return () => cancelRef.current();
  }, [open]);

  /** Whether to go ahead with `source`. One question at a time: a second one is refused. */
  const request = async (
    target: GroupMentionTarget,
    source: string,
    mode: Mode,
  ): Promise<boolean> => {
    const mayNotify =
      target.command === "remind" ? REMINDER_GROUP_WORD.test(source) : hasGroupMention(source);

    if (!mayNotify) return true;

    if (busy.current) return false;
    const key = JSON.stringify([target, mode, source]);

    if (approved.current === key) return true;

    attempt.current += 1;
    const mine = attempt.current;

    busy.current = true;
    setChecking(true);
    let title = fallbackTitle(source, target.command);
    let confirm = true;
    let timer: ReturnType<typeof setTimeout> | undefined;

    const abandoned = new Promise<null>((resolve) => {
      abandon.current = () => resolve(null);
    });

    try {
      const result = await Promise.race([
        composerActions.checkGroupMentions(
          target.roomId,
          target.threadId,
          source,
          target.newThread ?? null,
          target.previous ?? null,
          target.command ?? null,
        ),
        abandoned,
        new Promise<never>((_, reject) => {
          timer = setTimeout(
            () => reject(new Error("Group mention check timed out")),
            CHECK_TIMEOUT_MS,
          );
        }),
      ]);

      if (result === null) return false;

      title = confirmationTitle(result);
      confirm = result.confirm;
    } catch {
      // A failed estimate still asks before sending.
    } finally {
      clearTimeout(timer);

      if (attempt.current === mine) setChecking(false);
    }

    if (attempt.current !== mine) return false;

    if (!confirm || !mounted.current) {
      busy.current = false;

      if (confirm) onLeft?.();

      return !confirm;
    }

    return new Promise<boolean>((resolve) => {
      const next: Pending = {
        title,
        mode,
        finish: (confirmed) => {
          if (confirmed) approved.current = key;
          resolve(confirmed);
        },
      };

      pendingRef.current = next;
      setPending(next);
    });
  };

  const dialog = (
    <Dialog
      open={pending !== null}
      role="alertdialog"
      size="sm"
      title={pending?.title ?? "Notify recipients?"}
      description={
        pending?.mode === "Schedule" ? "The recipient count may change before sending." : undefined
      }
      onOpenChange={(open) => {
        if (!open) settle(false);
      }}
      {...(returnFocus === undefined ? {} : { returnFocus, returnFocusFirst: true })}
      footer={
        <>
          <Button variant="secondary" onClick={() => settle(false)}>
            Cancel
          </Button>
          <Button variant="primary" data-autofocus onClick={() => settle(true)}>
            {pending?.mode ?? "Send"}
          </Button>
        </>
      }
    />
  );

  return {
    request,
    dialog,
    asking: pending !== null,
    /** The check is out: what's being sent shouldn't change under it. */
    checking,
    cancel,
    forget: () => {
      approved.current = null;
    },
  };
}
