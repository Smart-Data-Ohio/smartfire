import { useNavigate } from "@tanstack/react-router";
import { type FormEvent, useId, useState } from "react";
import type { CreateSpinOff } from "../../gen/CreateSpinOff.ts";
import type { MessageDTO } from "../../store/model.ts";
import { useStore } from "../../store/store.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { Dialog } from "../../ui/dialog.tsx";
import { toast } from "../../ui/toast-store.ts";

/** Dialog to spin off a message into the same or another destination room. */
export default function SpinOffDialog({
  message,
  open,
  onOpenChange,
}: {
  readonly message: MessageDTO;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}) {
  const navigate = useNavigate();
  const rows = useStore((state) => state.sidebar.rows);
  const sourceRoom = useStore((state) => state.sidebar.rows[message.roomId]?.room ?? null);

  const sourceThread = useStore((state) =>
    message.threadId === null ? null : (state.threads[message.threadId] ?? null),
  );

  const rooms = Object.values(rows)
    .map((row) => row.room)
    .sort((a, b) => (a.name ?? "").localeCompare(b.name ?? ""));

  const [destRoomId, setDestRoomId] = useState(String(message.roomId));
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [saving, setSaving] = useState(false);
  const roomSelectId = useId();
  const titleId = useId();
  const bodyId = useId();

  const numericDest = Number(destRoomId);
  const destRoom = rows[numericDest]?.room ?? null;

  const crossesPrivacyBoundary =
    sourceThread?.visibility === "private" ||
    (numericDest !== message.roomId &&
      (sourceRoom?.kind !== "open" || destRoom?.kind === "direct"));

  const submit = (event: FormEvent) => {
    event.preventDefault();
    setSaving(true);

    const trimmedTitle = title.trim();
    const trimmedBody = body.trim();
    const payload: CreateSpinOff = { sourceMessageId: message.id };

    if (trimmedTitle !== "") {
      payload.title = trimmedTitle;
    }

    if (trimmedBody !== "") {
      payload.body = trimmedBody;
    }

    void actions.spinOffs
      .create(numericDest, payload)
      .then(
        (created) => {
          onOpenChange(false);
          void navigate({
            to: "/r/$roomId/m/$messageId",
            params: { roomId: created.childRoomId, messageId: created.childMessageId },
          });
        },
        (error: Error) => {
          toast({ title: "Couldn't spin off message", description: error.message, tone: "danger" });
        },
      )
      .finally(() => setSaving(false));
  };

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="Spin off to…"
      size="sm"
      footer={
        <>
          <Button variant="ghost" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button
            type="submit"
            form="spin-off-form"
            variant="primary"
            loading={saving}
            disabled={saving}
          >
            Create spin-off
          </Button>
        </>
      }
    >
      <form id="spin-off-form" className="settings-form" onSubmit={submit}>
        <div className="field">
          <label className="field-label" htmlFor={roomSelectId}>
            Destination channel
          </label>
          <select
            id={roomSelectId}
            className="input"
            value={destRoomId}
            onChange={(event) => setDestRoomId(event.target.value)}
          >
            {rooms.map((room) => (
              <option key={room.id} value={String(room.id)}>
                {room.name === null ? "Direct message" : `#${room.name}`}
              </option>
            ))}
          </select>
        </div>
        {crossesPrivacyBoundary ? (
          <p className="field-hint" role="note">
            Source text won&apos;t be copied across this privacy boundary.
          </p>
        ) : null}
        <div className="field">
          <label className="field-label" htmlFor={titleId}>
            Title
          </label>
          <input
            id={titleId}
            className="input"
            maxLength={160}
            placeholder="Optional"
            value={title}
            onChange={(event) => setTitle(event.target.value)}
          />
        </div>
        <div className="field">
          <label className="field-label" htmlFor={bodyId}>
            Message
          </label>
          <textarea
            id={bodyId}
            className="input settings-textarea"
            rows={3}
            placeholder="Optional"
            value={body}
            onChange={(event) => setBody(event.target.value)}
          />
        </div>
      </form>
    </Dialog>
  );
}
