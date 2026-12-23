import { useRef, useState } from "react";
import type { GroupMentionNewThread } from "../../gen/GroupMentionNewThread.ts";
import { composerActions } from "../../sync/composer-actions.ts";
import { Button } from "../../ui/button.tsx";
import { Dialog } from "../../ui/dialog.tsx";

type Mode = "Send" | "Schedule";

interface Pending {
  readonly count: number | null;
  readonly mode: Mode;
  readonly proceed: () => void;
  readonly finish: (confirmed: boolean) => void;
}

/** Only a lexical prefilter: the server owns Markdown parsing and the notification threshold. */
export const hasGroupMention = (source: string): boolean =>
  /(?<![\w\\@])@(channel|here|everyone)\b/.test(source);

export function useGroupMentionConfirmation(
  roomId: number,
  threadId: number | null,
  returnFocus: () => HTMLElement | null,
  newThread: GroupMentionNewThread | null = null,
) {
  const [pending, setPending] = useState<Pending | null>(null);
  const pendingRef = useRef<Pending | null>(null);
  const busy = useRef(false);
  const approved = useRef<string | null>(null);

  const request = async (source: string, mode: Mode, proceed: () => void): Promise<boolean> => {
    if (busy.current) return false;
    const key = `${roomId}:${threadId}:${JSON.stringify(newThread)}:${mode}:${source}`;

    if (!hasGroupMention(source) || approved.current === key) {
      proceed();

      return true;
    }

    busy.current = true;
    let count: number | null = null;
    let confirm = true;
    let timer: ReturnType<typeof setTimeout> | undefined;

    try {
      const result = await Promise.race([
        composerActions.checkGroupMentions(roomId, threadId, source, newThread),
        new Promise<never>((_, reject) => {
          timer = setTimeout(() => reject(new Error("Group mention check timed out")), 3000);
        }),
      ]);

      count = result.count;
      confirm = result.confirm;
    } catch {
      // A failed estimate still asks before sending.
    } finally {
      clearTimeout(timer);
    }

    if (!confirm) {
      approved.current = key;
      busy.current = false;
      proceed();

      return true;
    }

    return new Promise<boolean>((resolve) => {
      const next: Pending = {
        count,
        mode,
        proceed,
        finish: (confirmed) => {
          if (confirmed) approved.current = key;
          resolve(confirmed);
        },
      };

      pendingRef.current = next;
      setPending(next);
    });
  };

  const finish = (confirmed: boolean) => {
    const taken = pendingRef.current;

    if (taken === null) return;
    pendingRef.current = null;
    setPending(null);
    busy.current = false;
    taken.finish(confirmed);

    if (confirmed) taken.proceed();
  };

  const dialog = (
    <Dialog
      open={pending !== null}
      role="alertdialog"
      size="sm"
      title={
        pending?.count === null || pending === null
          ? "Notify people?"
          : `Notify ${pending.count} people?`
      }
      description={
        pending?.mode === "Schedule"
          ? "The number of people notified may change by the scheduled time."
          : undefined
      }
      onOpenChange={(open) => {
        if (!open) finish(false);
      }}
      returnFocus={returnFocus}
      returnFocusFirst
      footer={
        <>
          <Button variant="secondary" onClick={() => finish(false)}>
            Cancel
          </Button>
          <Button variant="primary" data-autofocus onClick={() => finish(true)}>
            {pending?.mode ?? "Send"}
          </Button>
        </>
      }
    />
  );

  return {
    request,
    dialog,
    forget: () => {
      approved.current = null;
    },
  };
}
