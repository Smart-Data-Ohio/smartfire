import { Link } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import type { MessageDTO } from "../../store/model.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { toast } from "../../ui/toast-store.ts";

/** Lineage strip shown above a spin-off root message when the viewer can read its source. */
export function SpinOffOriginStrip({ message }: { readonly message: MessageDTO }) {
  const origin = message.spunOffFrom;
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(origin?.spinOffTitle ?? "");
  const [saving, setSaving] = useState(false);

  if (origin == null) {
    return null;
  }

  const submit = (event: FormEvent) => {
    event.preventDefault();
    const title = draft.trim();

    if (title === "") return;

    setSaving(true);
    void actions.spinOffs
      .rename(message.id, title)
      .then(
        () => setEditing(false),
        (error: Error) =>
          toast({ title: "Couldn't rename spin-off", description: error.message, tone: "danger" }),
      )
      .finally(() => setSaving(false));
  };

  return (
    <div className="message-spin-off" data-spin-off-origin={origin.id}>
      <Icon name="arrow-up-right" size={12} className="message-spin-off-icon" />
      {editing ? (
        <form className="message-spin-off-form" onSubmit={submit}>
          <input
            className="input input-sm"
            value={draft}
            maxLength={160}
            aria-label="Spin-off title"
            // oxlint-disable-next-line jsx-a11y/no-autofocus -- the field opens on the person's own click
            autoFocus
            disabled={saving}
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Escape") {
                event.stopPropagation();
                setEditing(false);
              }
            }}
          />
          <Button type="submit" size="sm" variant="primary" loading={saving} disabled={saving}>
            Save
          </Button>
          <Button
            type="button"
            size="sm"
            variant="ghost"
            disabled={saving}
            onClick={() => setEditing(false)}
          >
            Cancel
          </Button>
        </form>
      ) : (
        <>
          <span className="message-spin-off-title">{origin.spinOffTitle}</span>
          {origin.sourceThreadId !== null ? (
            <Link
              to="/r/$roomId/t/$threadId"
              params={{ roomId: origin.sourceRoomId, threadId: origin.sourceThreadId }}
              search={{ m: origin.sourceMessageId }}
              className="message-spin-off-link"
              preload={false}
            >
              {origin.title}
            </Link>
          ) : (
            <Link
              to="/r/$roomId/m/$messageId"
              params={{ roomId: origin.sourceRoomId, messageId: origin.sourceMessageId }}
              className="message-spin-off-link"
              preload={false}
            >
              {origin.title}
            </Link>
          )}
          {origin.canRename ? (
            <button
              type="button"
              className="message-spin-off-rename"
              aria-label="Rename spin-off"
              onClick={() => {
                setDraft(origin.spinOffTitle);
                setEditing(true);
              }}
            >
              <Icon name="pencil" size={11} />
            </button>
          ) : null}
        </>
      )}
    </div>
  );
}
