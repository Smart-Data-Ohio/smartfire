import { useNavigate } from "@tanstack/react-router";
import { type FormEvent, useId, useRef, useState } from "react";
import type { CreateSpinOff } from "../../gen/CreateSpinOff.ts";
import type { MessageDTO } from "../../store/model.ts";
import { useStore } from "../../store/store.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { Dialog } from "../../ui/dialog.tsx";
import { toast } from "../../ui/toast-store.ts";
import { postingRefusal } from "./permissions.ts";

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
  const viewerRole = useStore((state) => state.me?.user.role ?? null);

  const rooms = Object.values(rows)
    .filter((row) => postingRefusal(row.room.postingMode, viewerRole) === null)
    .sort((a, b) => a.displayName.localeCompare(b.displayName));

  const [chosenRoomId, setChosenRoomId] = useState(message.roomId);

  const destRoomId = rooms.some((row) => row.room.id === chosenRoomId)
    ? chosenRoomId
    : (rooms[0]?.room.id ?? null);

  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [saving, setSaving] = useState(false);
  /** The last request sent and its id: the same one sent again never makes two. */
  const lastSent = useRef<{ readonly request: string; readonly id: string } | null>(null);
  const formId = useId();
  const roomSelectId = useId();
  const titleId = useId();
  const bodyId = useId();

  const submit = (event: FormEvent) => {
    event.preventDefault();

    if (saving || destRoomId === null) {
      return;
    }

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

    const request = JSON.stringify([destRoomId, payload]);

    if (lastSent.current?.request !== request) {
      lastSent.current = { request, id: crypto.randomUUID() };
    }

    payload.clientMessageId = lastSent.current.id;

    void actions.spinOffs
      .create(destRoomId, payload)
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
      dirty={title.trim() !== "" || body.trim() !== ""}
      footer={
        <>
          <Button variant="ghost" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button
            type="submit"
            form={formId}
            variant="primary"
            loading={saving}
            disabled={saving || destRoomId === null}
          >
            Create spin-off
          </Button>
        </>
      }
    >
      <form id={formId} className="settings-form" onSubmit={submit}>
        <div className="field">
          <label className="field-label" htmlFor={roomSelectId}>
            Destination channel
          </label>
          <select
            id={roomSelectId}
            className="input"
            value={destRoomId === null ? "" : String(destRoomId)}
            onChange={(event) => setChosenRoomId(Number(event.target.value))}
          >
            {rooms.map((row) => (
              <option key={row.room.id} value={String(row.room.id)}>
                {row.room.kind === "direct" ? row.displayName : `#${row.displayName}`}
              </option>
            ))}
          </select>
        </div>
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
