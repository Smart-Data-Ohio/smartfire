import { useNavigate, useRouter } from "@tanstack/react-router";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import type { RoomForm } from "../../gen/RoomForm.ts";
import { useStore } from "../../store/store.ts";
import type { ActionError } from "../../sync/run.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { Dialog, focusOnOpen } from "../../ui/dialog.tsx";
import { LiveStatus } from "../../ui/live-status.tsx";
import { Skeleton } from "../../ui/skeleton.tsx";
import { type TabItem, Tabs, tabId } from "../../ui/tabs.tsx";
import { TextField } from "../../ui/text-field.tsx";
import { toast } from "../../ui/toast-store.ts";
import { Toggle } from "../../ui/toggle.tsx";
import { BoardTagEditor } from "../boards/board-tag-editor.tsx";
import { AnnouncementSettings } from "./announcement-settings.tsx";
import { GithubSubscriptions } from "./github-subscriptions.tsx";
import { InboundEmailSection } from "./inbound-email.tsx";
import LeaveRoomDialog from "./leave-room-dialog.tsx";
import { MemberList } from "./member-list.tsx";
import {
  DEFAULT_VOICE_BITRATE,
  hasMemberList,
  hasVoiceBitrate,
  isDirty,
  kbps,
  leaveNoun,
  type ManagedKind,
  type RoomDraft,
  reconcileMembers,
  roomLabel,
  updateBody,
  VOICE_BITRATES,
} from "./room-forms.ts";
import { RoomIconButton } from "./room-icon-button.tsx";
import { WebhooksSection } from "./webhooks.tsx";
import "./rooms.css";

interface RoomSettingsDialogProps {
  readonly roomId: number;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  /** The tab to open on (a board's Tags, from its toolbar); General otherwise. */
  readonly initialTab?: "tags" | undefined;
}

type Load =
  | { readonly status: "loading" }
  | { readonly status: "error"; readonly message: string }
  | { readonly status: "ready"; readonly form: RoomForm };

/** A refetch of membership after subscribe or unsubscribe. Save waits until it succeeds. */
type MemberSync = "idle" | "pending" | "error";

type Tab = "general" | "members" | "tags" | "announcements" | "github" | "email" | "webhooks";

const NOUN = {
  open: "channel",
  closed: "channel",
  voice: "voice channel",
  stage: "stage",
  board: "board",
} as const satisfies Record<ManagedKind, string>;

function withMembership(form: RoomForm, next: RoomForm): RoomForm {
  return {
    ...form,
    userIds: next.userIds,
    memberIds: next.memberIds,
    users: next.users,
    candidateIds: next.candidateIds,
    displayMemberIds: next.displayMemberIds,
    stageRoles: next.stageRoles,
  };
}

function capitalised(text: string): string {
  return `${text.charAt(0).toUpperCase()}${text.slice(1)}`;
}

function managed(form: RoomForm): ManagedKind | null {
  return form.type === "direct" ? null : form.type;
}

function SettingsSkeleton() {
  return (
    <div className="room-settings-skeleton" aria-hidden="true">
      <span className="room-identity">
        <Skeleton width={44} height={44} radius="md" />
        <Skeleton width="70%" height={12} />
      </span>
      <Skeleton width="45%" height={10} />
      <Skeleton width="85%" height={10} />
    </div>
  );
}

/** The settings while they load, or why they didn't. */
function Pending({ load }: { readonly load: Load }) {
  return load.status === "error" ? (
    <p className="picker-note picker-error" role="alert">
      Couldn't load the settings: {load.message}
    </p>
  ) : (
    <SettingsSkeleton />
  );
}

/**
 * A room's settings (`/app/r/:id/settings`, the classic `rooms/<kind>/:id/edit` pages): its name
 * and icon, whether a text channel is private, who's in it (with stage roles), the voice bitrate
 * its calls target (for those who may change it), and Delete. A board
 * has the same name, icon and members, a way through to its automations, and (for those who may
 * edit it) its curated tags, which save as they change. Every room, including a board, can be made
 * an announcement room and subscribe GitHub repositories here; inbound email and incoming webhooks
 * are offered except on a board, and a board can't follow an announcement room.
 * The creator and administrators can change them; everyone else reads the room and is refused the
 * integrations (Webhooks isn't even offered to them, as the API refuses it). Nothing about the room
 * itself is written until "Save changes"; then the room's
 * header, sidebar row and member list update in place.
 */
export default function RoomSettingsDialog({
  roomId,
  open,
  onOpenChange,
  initialTab,
}: RoomSettingsDialogProps) {
  const navigate = useNavigate();
  const router = useRouter();
  const formId = useId();
  const tabsId = useId();
  const panelId = useId();
  const topicId = useId();
  const bitrateId = useId();
  const limitId = useId();
  const nameRef = useRef<HTMLInputElement | null>(null);
  const viewerId = useStore((state) => state.me?.user.id ?? state.boot?.user.id ?? 0);
  const liveMemberCount = useStore((state) => state.rooms[roomId]?.detail?.memberCount ?? null);
  const liveStageMembers = useStore((state) => state.stages[roomId]?.members ?? null);
  const [load, setLoad] = useState<Load>({ status: "loading" });
  const [kind, setKind] = useState<ManagedKind>("open");
  const [draft, setDraft] = useState<RoomDraft>({ name: "", iconName: null, userIds: [] });
  const [tab, setTab] = useState<Tab>("general");
  const [busy, setBusy] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const [confirmingLeave, setConfirmingLeave] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [iconError, setIconError] = useState<string | undefined>(undefined);
  const [problem, setProblem] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [memberSync, setMemberSync] = useState<MemberSync>("idle");
  const [memberSyncScope, setMemberSyncScope] = useState({ open, roomId });
  // Which opening of the dialog this is, and whether it's still open: a save or delete that
  // completes after the viewer closed it (or after it reopened) mustn't close or navigate again.
  const opening = useRef({ id: 0, open: false });
  const membershipForm = useRef<RoomForm | null>(null);
  const membershipSeq = useRef(0);
  // Bumped when this opening ends, so a refresh still in flight cannot block the next one.
  const membershipEpoch = useRef(0);

  if (memberSyncScope.open !== open || memberSyncScope.roomId !== roomId) {
    setMemberSyncScope({ open, roomId });
    membershipEpoch.current += 1;

    if (memberSync !== "idle") setMemberSync("idle");

    // Settings closed under it (say Back): the leave confirmation goes with them.
    if (confirmingLeave) setConfirmingLeave(false);
  }

  useEffect(() => {
    opening.current = open
      ? { id: opening.current.id + 1, open: true }
      : { ...opening.current, open: false };

    // Unmounting (say Back left the settings URL) ends the opening too.
    return () => {
      opening.current = { ...opening.current, open: false };
    };
  }, [open]);

  const close = () => {
    opening.current = { ...opening.current, open: false };
    membershipEpoch.current += 1;
    setMemberSync("idle");
    onOpenChange(false);
  };

  /**
   * Whether the viewer is still on this room (its settings or its conversation) when a delete or
   * a self-removal completes: the room vanishing can unmount the dialog first, but staying on a
   * room they no longer have is never right. Somewhere else (say Back left it), they stay put.
   */
  const stillOnRoom = () => new RegExp(`/r/${roomId}(/|$)`).test(router.state.location.pathname);

  /** A check, for a write's completion, that the opening it started in is still the one showing. */
  const stillShowing = () => {
    const id = opening.current.id;

    return () => opening.current.open && opening.current.id === id;
  };

  // Each opening reads the room afresh: someone else may have changed it since.
  useEffect(() => {
    if (!open) {
      return;
    }

    let live = true;

    setLoad({ status: "loading" });
    setTab(initialTab ?? "general");
    setProblem(null);
    setIconError(undefined);
    actions.rooms.editForm(roomId).then(
      (form) => {
        if (!live) return;

        setLoad({ status: "ready", form });
        setKind(managed(form) ?? "open");
        setDraft({
          name: form.name ?? "",
          iconName: form.iconName,
          userIds: form.userIds,
          topic: form.topic ?? "",
          voiceBitrate: form.voiceBitrate,
          voiceUserLimit: form.voiceUserLimit,
        });
      },
      (failure: Error) => {
        if (live) setLoad({ status: "error", message: failure.message });
      },
    );

    return () => {
      live = false;
    };
    // oxlint-disable-next-line react-hooks/exhaustive-deps -- the tab only matters as it opens
  }, [roomId, open]);

  const form = load.status === "ready" ? load.form : null;

  membershipForm.current = form;
  const readOnly = form === null || !form.canSubmit;
  const dirty = form !== null && isDirty(form, kind, draft);
  const topicCount = Array.from(draft.topic ?? "").length;
  const topicTooLong = Array.from((draft.topic ?? "").trim()).length > 1024;
  const noun = NOUN[kind];
  // What the room is now: the privacy toggle changes `kind` before anything is saved.
  const savedKind = form === null ? kind : (managed(form) ?? kind);

  // Prefer live room/stage facts over the snapshot captured when Settings opened.
  const stageMemberCount = savedKind === "stage" ? (liveStageMembers?.length ?? null) : null;
  const liveCount = liveMemberCount ?? stageMemberCount;
  const leaveMemberCount = liveCount ?? form?.userIds.length ?? null;

  const leaveStageRoles = liveStageMembers ?? form?.stageRoles;

  // Leaving the last seat of a room only its members can add people to strands it.
  const lastMember =
    form !== null && savedKind !== "open" && leaveMemberCount !== null && leaveMemberCount <= 1;

  const members = hasMemberList(kind);
  const emailable = kind !== "board";
  const taggable = kind === "board" && form !== null && form.canSubmit;
  // The webhook API admits exactly who may submit this form: the creator and administrators.
  // A board never takes webhook posts, so it doesn't offer them.
  const hookable = kind !== "board" && form !== null && form.canSubmit;
  // Like the integrations, only those who may change the room see its voice bitrate.
  const bitrateEditable = hasVoiceBitrate(kind) && form?.canSubmit === true;

  const shownTab: Tab =
    (tab === "members" && !members) ||
    (tab === "email" && !emailable) ||
    (tab === "tags" && !taggable) ||
    (tab === "webhooks" && !hookable)
      ? "general"
      : tab;

  const tabItems: TabItem[] = [{ value: "general", label: "General", icon: "settings" }];

  if (members) {
    tabItems.push({ value: "members", label: `Members · ${draft.userIds.length}`, icon: "users" });
  }

  if (taggable) {
    tabItems.push({ value: "tags", label: "Tags", icon: "hash" });
  }

  tabItems.push({ value: "announcements", label: "Announcements", icon: "megaphone" });

  tabItems.push({ value: "github", label: "GitHub", icon: "code" });

  if (emailable) {
    tabItems.push({ value: "email", label: "Email", icon: "inbox" });
  }

  if (hookable) {
    tabItems.push({ value: "webhooks", label: "Webhooks", icon: "link" });
  }

  const canConvert =
    form !== null &&
    !readOnly &&
    (kind === "open" || kind === "closed") &&
    form.conversionTypes.includes(kind === "open" ? "closed" : "open");

  const loading = form === null;
  const touched = useRef(false);

  // Whether the viewer clicked or typed while the form was loading.
  useEffect(() => {
    if (!loading) {
      return;
    }

    touched.current = false;

    const mark = () => {
      touched.current = true;
    };

    document.addEventListener("pointerdown", mark, true);
    document.addEventListener("keydown", mark, true);

    return () => {
      document.removeEventListener("pointerdown", mark, true);
      document.removeEventListener("keydown", mark, true);
    };
  }, [loading]);

  // The dialog took initial focus while the form was loading (its Close button: the fields
  // weren't there yet). Once the form is in, the name field gets it, unless the viewer has
  // already moved on to something that's still there.
  useLayoutEffect(() => {
    const input = nameRef.current;

    if (loading || readOnly || input === null) {
      return;
    }

    const dialog = input.closest("dialog");
    const active = document.activeElement;

    const lost =
      active === null ||
      active === document.body ||
      active === dialog ||
      (dialog !== null && !dialog.contains(active));

    if (lost || !touched.current) {
      focusOnOpen(input);
    }
  }, [loading, readOnly]);

  const agentIds = new Set(
    form?.users.filter((user) => user.agent !== null).map((user) => user.id),
  );

  /**
   * Subscribe and unsubscribe add or remove the GitHub bot on the server. The dialog's member
   * list is what Save sends, so it has to include that change or the next save drops the bot.
   * The delta comes from a refetch, and unsaved member edits are left in place. Save stays off
   * until that refetch succeeds: one started while it is in flight, or after it failed, would
   * still send the member list from before the bot changed.
   */
  const reconcileMembership = () => {
    const seq = membershipSeq.current + 1;

    membershipSeq.current = seq;

    const epoch = membershipEpoch.current;
    const showing = stillShowing();
    const before = membershipForm.current?.userIds ?? [];

    setMemberSync("pending");

    const applies = () =>
      membershipEpoch.current === epoch && showing() && membershipSeq.current === seq;

    actions.rooms.editForm(roomId).then(
      (next) => {
        if (!applies()) return;

        setMemberSync("idle");
        setLoad((current) =>
          current.status === "ready"
            ? { status: "ready", form: withMembership(current.form, next) }
            : current,
        );
        setDraft((draft) => ({
          ...draft,
          userIds: reconcileMembers(draft.userIds, before, next.userIds),
        }));
      },
      () => {
        if (applies()) setMemberSync("error");
      },
    );
  };

  const edit = (patch: Partial<RoomDraft>) => {
    setDraft((current) => ({ ...current, ...patch }));
    setProblem(null);

    if (patch.iconName !== undefined) setIconError(undefined);
  };

  const fail = (title: string) => (failure: ActionError) => {
    setBusy(false);
    setDeleting(false);

    const icon = failure.fields.iconName?.[0];

    if (failure.tag === "Validation" && icon !== undefined) {
      setTab("general");
      setIconError(`That icon ${icon}.`);
      setAttempt((count) => count + 1);
    } else if (failure.tag === "Validation") {
      setProblem(failure.message);
    } else {
      toast({ title, description: failure.message, tone: "danger" });
    }
  };

  const save = () => {
    if (form === null || readOnly || busy || !dirty || topicTooLong || memberSync !== "idle") {
      return;
    }

    setBusy(true);

    const showing = stillShowing();

    actions.rooms.update(roomId, updateBody(form, kind, draft)).then((result) => {
      setBusy(false);

      if (result.detail === null) {
        // They took themselves out: the room is gone from their sidebar. Leaving the settings URL
        // closes the dialog; replacing it keeps Back from stepping into the room they left.
        toast({ title: `You left ${roomLabel(result.room.kind, result.room.name ?? "the room")}` });

        if (showing() || stillOnRoom()) void navigate({ to: "/", replace: true });
      } else {
        if (showing()) close();

        toast({ title: "Changes saved", tone: "success" });
      }
    }, fail("Couldn't save the changes"));
  };

  const remove = () => {
    if (form === null) return;

    setDeleting(true);

    const showing = stillShowing();

    actions.rooms.remove(roomId).then(
      () => {
        setDeleting(false);
        setConfirming(false);
        toast({ title: `Deleted ${roomLabel(kind, form.name ?? form.displayName)}` });

        // Leaving the settings URL closes the dialog (stepping back would land on the deleted room).
        if (showing() || stillOnRoom()) void navigate({ to: "/", replace: true });
      },
      fail(`Couldn't delete the ${noun}`),
    );
  };

  const title = `${capitalised(noun)} settings`;

  const description =
    form === null ? undefined : (
      <span className="room-form-description">{roomLabel(kind, form.displayName)}</span>
    );

  const footer = readOnly ? (
    <Button variant="secondary" onClick={close}>
      Close
    </Button>
  ) : (
    <>
      {memberSync === "pending" ? (
        <LiveStatus as="span" className="room-form-dirty">
          Updating members…
        </LiveStatus>
      ) : memberSync === "error" ? (
        <p className="picker-note picker-error room-form-load-error room-member-sync" role="alert">
          <span>Couldn't update the member list.</span>
          <Button variant="link" size="sm" onClick={reconcileMembership}>
            Try again
          </Button>
        </p>
      ) : dirty ? (
        <span className="room-form-dirty enter-fade" aria-live="polite">
          Unsaved changes
        </span>
      ) : null}
      <Button variant="secondary" onClick={close}>
        Cancel
      </Button>
      <Button
        type="submit"
        form={formId}
        variant="primary"
        disabled={!dirty || topicTooLong || memberSync !== "idle"}
        loading={busy}
        loadingLabel="Saving…"
      >
        Save changes
      </Button>
    </>
  );

  const general =
    form === null ? null : (
      <div className="room-settings-general">
        <div className="room-identity">
          <RoomIconButton
            kind={kind}
            iconName={draft.iconName}
            disabled={readOnly}
            invalid={iconError !== undefined}
            onChange={(iconName) => edit({ iconName })}
          />
          <TextField
            label="Name"
            className="room-name-input"
            value={draft.name}
            placeholder={form.displayName}
            autoComplete="off"
            spellCheck={false}
            maxLength={100}
            disabled={readOnly}
            ref={nameRef}
            data-autofocus={readOnly ? undefined : true}
            error={iconError}
            attempt={attempt}
            onChange={(event) => edit({ name: event.target.value })}
          />
        </div>
        <div className="field">
          <label className="field-label" htmlFor={topicId}>
            Topic
          </label>
          <textarea
            id={topicId}
            className="input room-topic-input"
            rows={4}
            value={draft.topic ?? ""}
            disabled={readOnly}
            aria-describedby={`${topicId}-count`}
            aria-invalid={topicTooLong || undefined}
            onChange={(event) => edit({ topic: event.target.value })}
          />
          <p className="field-hint" id={`${topicId}-count`}>
            {topicCount} / 1024
          </p>
          {topicTooLong ? (
            <p className="field-error" role="alert">
              Topic must be 1024 characters or fewer.
            </p>
          ) : null}
        </div>
        {bitrateEditable ? (
          <>
            <div className="field">
              <label className="field-label" htmlFor={bitrateId}>
                Voice bitrate
              </label>
              <select
                id={bitrateId}
                className="input"
                value={`${draft.voiceBitrate ?? ""}`}
                aria-describedby={`${bitrateId}-hint`}
                onChange={(event) => {
                  const value = event.target.value;

                  edit({ voiceBitrate: value === "" ? null : Number(value) });
                }}
              >
                <option value="">Default ({kbps(DEFAULT_VOICE_BITRATE)})</option>
                {VOICE_BITRATES.map((bitrate) => (
                  <option key={bitrate} value={`${bitrate}`}>
                    {kbps(bitrate)}
                  </option>
                ))}
              </select>
              <p className="field-hint" id={`${bitrateId}-hint`}>
                Higher bitrates sound better in calls here but use more bandwidth. Takes effect the
                next time someone joins.
              </p>
            </div>
            <div className="field">
              <label className="field-label" htmlFor={limitId}>
                Voice user limit
              </label>
              <select
                id={limitId}
                className="input"
                value={`${draft.voiceUserLimit ?? ""}`}
                aria-describedby={`${limitId}-hint`}
                onChange={(event) =>
                  edit({
                    voiceUserLimit: event.target.value === "" ? null : Number(event.target.value),
                  })
                }
              >
                <option value="">No limit</option>
                {Array.from({ length: 99 }, (_, index) => index + 1).map((limit) => (
                  <option key={limit} value={limit}>
                    {limit}
                  </option>
                ))}
              </select>
              <p className="field-hint" id={`${limitId}-hint`}>
                Room administrators can join even when the room is full.
              </p>
            </div>
          </>
        ) : null}
        {canConvert ? (
          <div className="room-privacy">
            <Toggle
              checked={kind === "closed"}
              onCheckedChange={(next) => {
                setKind(next ? "closed" : "open");
                setProblem(null);
              }}
              label="Private channel"
              description={
                kind === "closed"
                  ? "Only its members can see it. Manage who's in it under Members."
                  : "Anyone in the workspace can find and join it."
              }
            />
          </div>
        ) : null}
        {kind === "board" && form.canSubmit ? (
          <div className="room-privacy">
            <Button
              variant="secondary"
              icon="settings"
              onClick={() => {
                void navigate({ to: "/r/$roomId/automations", params: { roomId } });
              }}
            >
              Board automations
            </Button>
          </div>
        ) : null}
        {readOnly ? (
          <p className="room-readonly-note">
            Only the person who made this {noun} and administrators can change it.
          </p>
        ) : null}
        {form.canLeave ? (
          <section className="room-danger" aria-label="Leave">
            <div className="room-danger-text">
              <span className="room-danger-title">Leave this {leaveNoun(savedKind)}</span>
              <span className="room-danger-hint">
                {savedKind === "open"
                  ? "You can rejoin anytime from Browse channels."
                  : lastMember
                    ? "You're the last member. If you leave, nobody can add anyone back."
                    : "You won't see it until someone adds you back."}
              </span>
            </div>
            <Button
              variant="danger"
              size="sm"
              icon="log-out"
              onClick={() => setConfirmingLeave(true)}
            >
              Leave…
            </Button>
          </section>
        ) : null}
        {form.canDelete ? (
          <section className="room-danger" aria-label="Delete">
            <div className="room-danger-text">
              <span className="room-danger-title">Delete this {noun}</span>
              <span className="room-danger-hint">
                Its messages, threads and files go for everyone. This can't be undone.
              </span>
            </div>
            <Button variant="danger" size="sm" icon="trash" onClick={() => setConfirming(true)}>
              Delete…
            </Button>
          </section>
        ) : null}
      </div>
    );

  const body =
    form === null ? (
      <Pending load={load} />
    ) : (
      <form
        id={formId}
        className={tabItems.length > 4 ? "room-form room-form-crowded" : "room-form"}
        noValidate
        onSubmit={(event) => {
          event.preventDefault();

          // Enter in a GitHub or email control must not save the room around it.
          const active = document.activeElement;

          if (active instanceof HTMLElement && active.closest("[data-room-integration]") !== null) {
            return;
          }

          save();
        }}
      >
        {/* The panel stays put when Members appears, so a focused privacy toggle isn't remounted. */}
        <Tabs
          id={tabsId}
          panelId={panelId}
          items={tabItems}
          value={shownTab}
          onValueChange={(value) => {
            if (
              value === "members" ||
              value === "tags" ||
              value === "announcements" ||
              value === "github" ||
              value === "email" ||
              value === "webhooks"
            ) {
              setTab(value);
            } else {
              setTab("general");
            }
          }}
          label="Settings sections"
        />
        <div
          key={shownTab}
          id={panelId}
          role="tabpanel"
          className="room-tab-panel enter-fade"
          aria-labelledby={tabId(tabsId, shownTab)}
        >
          {shownTab === "general" ? general : null}
          {shownTab === "members" ? (
            <MemberList
              candidateIds={form.candidateIds}
              memberIds={draft.userIds}
              savedIds={form.userIds}
              onChange={(userIds) => edit({ userIds })}
              viewerId={viewerId}
              stageRoles={form.stageRoles}
              agentIds={agentIds}
              readOnly={readOnly}
            />
          ) : null}
          {shownTab === "tags" ? <BoardTagEditor roomId={roomId} /> : null}
          {shownTab === "announcements" ? (
            <AnnouncementSettings roomId={roomId} kind={kind} manage={!readOnly} />
          ) : null}
          {shownTab === "github" ? (
            <GithubSubscriptions roomId={roomId} onMembership={reconcileMembership} />
          ) : null}
          {shownTab === "email" ? <InboundEmailSection roomId={roomId} /> : null}
          {shownTab === "webhooks" ? <WebhooksSection roomId={roomId} open={open} /> : null}
        </div>
        {problem === null ? null : (
          <p className="picker-note picker-error" role="alert">
            {problem}
          </p>
        )}
      </form>
    );

  return (
    <>
      <Dialog
        open={open}
        onOpenChange={(next) => (next ? onOpenChange(true) : close())}
        title={title}
        description={description}
        footer={footer}
        dirty={dirty}
      >
        {body}
      </Dialog>
      <Dialog
        open={confirming}
        onOpenChange={(next) => (deleting ? undefined : setConfirming(next))}
        role="alertdialog"
        size="sm"
        title={`Delete ${form === null ? noun : roomLabel(kind, form.displayName)}?`}
        description={`Everyone loses the ${noun} and everything in it. This can't be undone.`}
        footer={
          <>
            <Button variant="secondary" onClick={() => setConfirming(false)} data-autofocus>
              Keep it
            </Button>
            <Button variant="danger" loading={deleting} loadingLabel="Deleting…" onClick={remove}>
              Delete {noun}
            </Button>
          </>
        }
      />
      {form === null ? null : (
        <LeaveRoomDialog
          roomId={roomId}
          kind={savedKind}
          displayName={form.displayName}
          memberCount={leaveMemberCount}
          {...(leaveStageRoles === undefined ? {} : { stageRoles: leaveStageRoles })}
          // Leaving takes them home from the room, which closes settings; anywhere else (say Back
          // left it meanwhile), settings are already closed.
          open={open && confirmingLeave}
          onOpenChange={setConfirmingLeave}
        />
      )}
    </>
  );
}
