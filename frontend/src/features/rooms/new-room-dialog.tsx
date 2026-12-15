import { useNavigate } from "@tanstack/react-router";
import { type KeyboardEvent, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { useStore as useZustand } from "zustand";
import type { DirectCandidate } from "../../gen/DirectCandidate.ts";
import type { RoomForm } from "../../gen/RoomForm.ts";
import { useStore } from "../../store/store.ts";
import type { ActionError } from "../../sync/run.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { Dialog, focusOnOpen } from "../../ui/dialog.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { TextField } from "../../ui/text-field.tsx";
import { toast } from "../../ui/toast-store.ts";
import { Toggle } from "../../ui/toggle.tsx";
import { PeoplePicker } from "../directs/people-picker.tsx";
import { pickerOptions, removeLast } from "../directs/picker.ts";
import { UNKNOWN_NAME, useUser } from "../people/people.ts";
import { UserAvatar } from "../people/user-avatar.tsx";
import { KindCards } from "./kind-cards.tsx";
import { newRoomPreset } from "./new-room-store.ts";
import {
  availableChannels,
  type Channel,
  channelOf,
  createBody,
  hasMemberList,
  kindOf,
  type ManagedKind,
  privacyChoice,
} from "./room-forms.ts";
import { RoomIconButton } from "./room-icon-button.tsx";
import "./rooms.css";

interface NewRoomDialogProps {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}

type Step = "details" | "members";

/** Nobody is turned away for numbers: a room holds the whole workspace. */
const NO_LIMIT = Number.MAX_SAFE_INTEGER;

const TITLE = {
  text: "Create a channel",
  voice: "Create a voice channel",
  stage: "Create a stage",
  board: "Create a board",
} as const satisfies Record<Channel, string>;

const ROOM_WORD = {
  text: "channel",
  voice: "voice channel",
  stage: "stage",
  board: "board",
} as const satisfies Record<Channel, string>;

const MEMBERS_HINT = {
  closed: "Only the people you add can see this channel or its history.",
  voice: "The people you add see this channel in their sidebar and can drop in.",
  stage: "You host. The people you add join as listeners; you can bring them up to speak later.",
  board: "The people you add can see the board, post, and pick up tasks.",
} as const;

/** The create form for each kind, fetched fresh per dialog opening so candidates stay current. */
function useNewForms(open: boolean, kind: ManagedKind) {
  const [wasOpen, setWasOpen] = useState(false);
  const [forms, setForms] = useState<Partial<Record<ManagedKind, RoomForm>>>({});
  const [error, setError] = useState<string | null>(null);
  const [tries, setTries] = useState(0);

  if (open !== wasOpen) {
    setWasOpen(open);

    if (open) {
      setForms({});
      setError(null);
    }
  }

  const loaded = forms[kind] !== undefined;

  useEffect(() => {
    if (!open || loaded) {
      return;
    }

    // A new kind or a retry starts clean; the error shows again only if this load fails too.
    setError(null);

    let live = true;

    actions.rooms.newForm(kind).then(
      (form) => {
        if (!live) return;

        setForms((current) => ({ ...current, [kind]: form }));
        setError(null);
      },
      (failure: Error) => {
        if (live) setError(failure.message);
      },
    );

    return () => {
      live = false;
    };
  }, [open, kind, loaded, tries]);

  // The first form that arrives says which types the workspace lets the viewer create.
  const any = forms.open ?? forms.closed ?? forms.voice ?? forms.stage ?? forms.board ?? null;

  return {
    form: forms[kind] ?? null,
    allowed: any?.allowedTypes ?? null,
    error,
    retry: () => setTries((count) => count + 1),
  };
}

function candidatesOf(form: RoomForm | null, viewerId: number): readonly DirectCandidate[] | null {
  if (form === null) {
    return null;
  }

  const agents = new Set(form.users.filter((user) => user.agent !== null).map((user) => user.id));

  return form.candidateIds
    .filter((id) => id !== viewerId)
    .map((userId) => ({ userId, agent: agents.has(userId), starred: false }));
}

const MAX_OPEN_MATCHES = 6;

function OpenMemberChip({
  userId,
  onRemove,
}: {
  readonly userId: number;
  readonly onRemove: () => void;
}) {
  const name = useUser(userId)?.name ?? UNKNOWN_NAME;

  return (
    <span className="picker-chip enter-chip">
      <UserAvatar userId={userId} size={20} decorative />
      <span className="picker-chip-name">{name}</span>
      <button
        type="button"
        className="picker-chip-remove"
        aria-label={`Remove ${name}`}
        tabIndex={-1}
        onClick={onRemove}
      >
        <Icon name="x" size={12} />
      </button>
    </span>
  );
}

/** Optional inline search-to-add picker for public channels so creation stays one step. */
function OpenChannelMemberPicker({
  candidates,
  selected,
  disabled,
  onSelectedChange,
}: {
  readonly candidates: readonly DirectCandidate[] | null;
  readonly selected: readonly number[];
  readonly disabled: boolean;
  readonly onSelectedChange: (selected: readonly number[]) => void;
}) {
  const id = useId();
  const inputRef = useRef<HTMLInputElement | null>(null);
  const [query, setQuery] = useState("");
  const [activeIndex, setActiveIndex] = useState(0);
  const [wasDisabled, setWasDisabled] = useState(disabled);
  const users = useStore((state) => state.users);

  if (disabled !== wasDisabled) {
    setWasDisabled(disabled);

    if (disabled) {
      setQuery("");
      setActiveIndex(0);
    }
  }

  const effectiveQuery = disabled ? "" : query;
  const chosen = new Set(selected);

  const matches =
    disabled || candidates === null || effectiveQuery.trim() === ""
      ? []
      : pickerOptions(candidates, users, effectiveQuery, chosen).slice(0, MAX_OPEN_MATCHES);

  const active = Math.min(activeIndex, Math.max(matches.length - 1, 0));
  const activeMatch = matches[active];

  const add = (userId: number) => {
    if (!chosen.has(userId)) {
      onSelectedChange([...selected, userId]);
    }

    setQuery("");
    setActiveIndex(0);
    inputRef.current?.focus();
  };

  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing || disabled) return;

    if ((event.key === "ArrowDown" || event.key === "ArrowUp") && matches.length > 0) {
      event.preventDefault();
      setActiveIndex(
        (active + (event.key === "ArrowDown" ? 1 : -1) + matches.length) % matches.length,
      );
    } else if (event.key === "Backspace" && effectiveQuery === "" && selected.length > 0) {
      event.preventDefault();
      onSelectedChange(removeLast(selected));
    } else if (event.key === "Enter") {
      event.preventDefault();

      if (activeMatch !== undefined) {
        add(activeMatch.userId);
      }
    } else if (event.key === "Escape" && effectiveQuery !== "") {
      event.preventDefault();
      event.stopPropagation();
      setQuery("");
    }
  };

  const inputId = `${id}-input`;

  return (
    <div className="member-add">
      {/* oxlint-disable-next-line jsx-a11y/click-events-have-key-events, jsx-a11y/no-static-element-interactions -- keyboard interaction lives on the combobox input. container forwards padding clicks to the combobox input */}
      <div
        className="picker-field room-open-picker-field"
        data-disabled={disabled || undefined}
        onClick={(event) => {
          if (disabled) return;

          if (event.target instanceof Element && event.target.closest("button") !== null) {
            return;
          }

          inputRef.current?.focus();
        }}
      >
        <label htmlFor={inputId} className="room-open-picker-label">
          <Icon name="user-plus" size={16} className="member-add-icon" />
          <span className="visually-hidden">Add people</span>
        </label>
        {disabled
          ? null
          : selected.map((userId) => (
              <OpenMemberChip
                key={userId}
                userId={userId}
                onRemove={() => onSelectedChange(selected.filter((member) => member !== userId))}
              />
            ))}
        <input
          id={inputId}
          ref={inputRef}
          className="picker-input"
          type="text"
          role="combobox"
          aria-expanded={!disabled && matches.length > 0}
          aria-controls={`${id}-matches`}
          aria-autocomplete="list"
          aria-activedescendant={
            disabled || activeMatch === undefined ? undefined : `${id}-${activeMatch.userId}`
          }
          placeholder={
            disabled
              ? "Everyone in the workspace will be added"
              : selected.length === 0
                ? "Add people (optional)"
                : ""
          }
          autoComplete="off"
          spellCheck={false}
          disabled={disabled}
          value={effectiveQuery}
          onChange={(event) => {
            setQuery(event.target.value);
            setActiveIndex(0);
          }}
          onKeyDown={onKeyDown}
        />
      </div>
      {!disabled && candidates !== null && effectiveQuery.trim() !== "" ? (
        <div
          id={`${id}-matches`}
          // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- the input keeps focus while navigating these results
          role="listbox"
          aria-label="People"
          className="member-matches enter-fade"
        >
          {matches.map((match) => (
            // The input owns the keyboard (aria-activedescendant); options take clicks.
            // oxlint-disable-next-line jsx-a11y/click-events-have-key-events -- the combobox input handles the keys.
            <div
              key={match.userId}
              id={`${id}-${match.userId}`}
              // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- the input tracks this option with aria-activedescendant
              role="option"
              tabIndex={-1}
              aria-selected={false}
              className="picker-option"
              data-active={match === activeMatch || undefined}
              onPointerMove={() => setActiveIndex(matches.indexOf(match))}
              onClick={() => add(match.userId)}
            >
              <UserAvatar userId={match.userId} size={24} presence decorative />
              <span className="picker-option-text">
                <span className="picker-option-name">{match.name}</span>
              </span>
              {match.agent ? <span className="picker-tag">Agent</span> : null}
              <Icon name="plus" size={14} className="member-match-add" />
            </div>
          ))}
          {matches.length === 0 ? (
            <p className="picker-empty">Nobody else matches “{effectiveQuery.trim()}”.</p>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

/**
 * Create a room (the sidebar's "+", its workspace menu, the PWA shortcut, classic "new room"
 * links): pick the kind as a card, name it and give it an icon, choose whether a text channel is
 * private (or, for a public channel, optionally pick people or add everyone), then (for every
 * kind but a public channel) who's in it. Opens the room it made.
 */
export default function NewRoomDialog({ open, onOpenChange }: NewRoomDialogProps) {
  const navigate = useNavigate();
  const formId = useId();
  const preset = useZustand(newRoomPreset, (state) => state.kind);
  const viewerId = useStore((state) => state.me?.user.id ?? state.boot?.user.id ?? 0);
  const [wasOpen, setWasOpen] = useState(false);
  // The kind this opening started from: a later preset doesn't make the form dirty.
  const [opening, setOpening] = useState<typeof preset>(preset);
  const [channel, setChannel] = useState<Channel>("text");
  const [isPrivate, setPrivate] = useState(false);
  const [addEveryone, setAddEveryone] = useState(false);
  const [name, setName] = useState("");
  const [iconName, setIconName] = useState<string | null>(null);
  const [members, setMembers] = useState<readonly number[]>([]);
  const [step, setStep] = useState<Step>("details");
  const [direction, setDirection] = useState<"forward" | "back">("forward");
  const [busy, setBusy] = useState(false);
  // The last create sent in this opening: trying the same room again after a lost reply reuses
  // its key (and gets the room it made); any change to what's asked for is a new attempt.
  const lastSent = useRef<{ readonly key: string; readonly request: string } | null>(null);

  const [problem, setProblem] = useState<{ field: "iconName" | "other"; message: string } | null>(
    null,
  );

  const [attempt, setAttempt] = useState(0);
  const stepRef = useRef<HTMLDivElement | null>(null);

  if (open !== wasOpen) {
    setWasOpen(open);

    if (open) {
      setOpening(preset);
      setChannel(channelOf(preset));
      setPrivate(preset === "closed");
      setAddEveryone(false);
      setName("");
      setIconName(null);
      setMembers([]);
      setStep("details");
      setDirection("forward");
      setBusy(false);
      setProblem(null);
      lastSent.current = null;
    }
  }

  const choice = useNewForms(open, kindOf(channel, isPrivate));
  const allowed = choice.allowed;

  const available: readonly Channel[] =
    allowed === null ? ["text", "voice", "stage", "board"] : availableChannels(allowed);

  const privacy = allowed === null ? "both" : privacyChoice(allowed);
  const effectivePrivate = privacy === "both" ? isPrivate : privacy === "closed";
  const kind = kindOf(channel, effectivePrivate);
  const { form } = choice;

  const dirty =
    name !== "" ||
    iconName !== null ||
    members.length > 0 ||
    addEveryone ||
    step !== "details" ||
    channel !== channelOf(opening) ||
    isPrivate !== (opening === "closed");

  const needsMembers = hasMemberList(kind);
  // Nothing is created from a form that hasn't loaded: its default name is the server's.
  const ready = form !== null;
  const placeholder = form?.name ?? "";
  const candidates = candidatesOf(form, viewerId);

  // A step that comes in takes focus at its first field, as the dialog does when it opens.
  useLayoutEffect(() => {
    const field = stepRef.current?.querySelector<HTMLElement>("[data-autofocus]");

    if (step === "members" && field !== null && field !== undefined) {
      focusOnOpen(field);
    }
  }, [step]);

  const fail = (failure: ActionError) => {
    setBusy(false);

    const iconProblem = failure.fields.iconName?.[0];

    if (failure.tag === "Validation" && iconProblem !== undefined) {
      setProblem({ field: "iconName", message: `That icon ${iconProblem}.` });
      setAttempt((count) => count + 1);
      setDirection("back");
      setStep("details");

      return;
    }

    if (failure.tag === "Validation") {
      setProblem({ field: "other", message: failure.message });

      return;
    }

    toast({ title: "Couldn't create the room", description: failure.message, tone: "danger" });
  };

  const create = () => {
    if (busy || form === null) {
      return;
    }

    setBusy(true);
    setProblem(null);

    const draft = {
      name,
      iconName,
      userIds: kind === "open" ? (addEveryone ? [] : members) : [viewerId, ...members],
      addEveryone: kind === "open" && addEveryone,
    };

    const request = JSON.stringify(createBody(kind, draft, form.name, ""));
    const previous = lastSent.current;

    const key =
      previous !== null && previous.request === request ? previous.key : crypto.randomUUID();

    lastSent.current = { key, request };

    const body = createBody(kind, draft, form.name, key);

    actions.rooms.create(body).then((result) => {
      setBusy(false);
      onOpenChange(false);
      void navigate({ to: "/r/$roomId", params: { roomId: result.room.id } });
    }, fail);
  };

  const next = () => {
    if (!ready) {
      return;
    }

    if (needsMembers) {
      setDirection("forward");
      setStep("members");
    } else {
      create();
    }
  };

  const back = () => {
    setDirection("back");
    setStep("details");
  };

  const roomWord = ROOM_WORD[channel];
  const shownName = name.trim() === "" ? placeholder : name.trim();

  const footer =
    step === "details" ? (
      <>
        <Button variant="secondary" onClick={() => onOpenChange(false)}>
          Cancel
        </Button>
        <Button
          type="submit"
          form={formId}
          variant="primary"
          loading={busy}
          loadingLabel="Creating…"
          disabled={!ready}
          {...(needsMembers ? { trailingIcon: "chevron-right" as const } : {})}
        >
          {needsMembers ? "Next" : `Create ${roomWord}`}
        </Button>
      </>
    ) : (
      <>
        <Button variant="ghost" icon="chevron-left" className="room-form-back" onClick={back}>
          Back
        </Button>
        <Button
          variant="primary"
          loading={busy}
          loadingLabel="Creating…"
          disabled={!ready}
          onClick={create}
        >
          {members.length === 0 ? `Create with just you` : `Create ${roomWord}`}
        </Button>
      </>
    );

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title={step === "details" ? TITLE[channel] : "Add people"}
      dirty={dirty}
      description={
        step === "members" && kind !== "open" ? (
          <span className="room-form-description">
            <strong>{shownName}</strong> · {MEMBERS_HINT[kind]}
          </span>
        ) : undefined
      }
      footer={footer}
    >
      <div
        key={step}
        ref={stepRef}
        className="room-step"
        data-direction={direction}
        data-step={step}
      >
        {step === "details" ? (
          <form
            id={formId}
            className="room-form"
            noValidate
            onSubmit={(event) => {
              event.preventDefault();
              next();
            }}
          >
            <KindCards
              value={channel}
              available={available}
              onValueChange={(next) => {
                setChannel(next);
                setProblem(null);
              }}
            />
            <div className="room-identity">
              <RoomIconButton
                kind={kind}
                iconName={iconName}
                invalid={problem?.field === "iconName"}
                onChange={(next) => {
                  setIconName(next);
                  setProblem(null);
                }}
              />
              <TextField
                label="Name"
                className="room-name-input"
                value={name}
                placeholder={placeholder}
                autoComplete="off"
                spellCheck={false}
                maxLength={100}
                data-autofocus
                error={problem?.field === "iconName" ? problem.message : undefined}
                attempt={attempt}
                onChange={(event) => {
                  setName(event.target.value);
                }}
              />
            </div>
            {channel === "text" && privacy === "both" ? (
              <div className="room-privacy">
                <Toggle
                  checked={isPrivate}
                  onCheckedChange={(next) => {
                    setPrivate(next);

                    if (next) {
                      setAddEveryone(false);
                    }

                    setProblem(null);
                  }}
                  label={<span className="room-privacy-label">Private channel</span>}
                  description={
                    isPrivate
                      ? "Only the people you add can see it."
                      : "Anyone in the workspace can find and join it."
                  }
                />
              </div>
            ) : null}
            {kind === "open" ? (
              <div className="room-privacy room-open-members">
                <Toggle
                  checked={addEveryone}
                  onCheckedChange={(next) => {
                    setAddEveryone(next);

                    if (next) {
                      setMembers([]);
                    }

                    setProblem(null);
                  }}
                  label={<span className="room-privacy-label">Add everyone in the workspace</span>}
                  description={
                    addEveryone
                      ? "Every active person in the workspace will be added right away."
                      : "Starts with just you and anyone you add. Others can join anytime."
                  }
                />
                <OpenChannelMemberPicker
                  candidates={candidates}
                  selected={members}
                  disabled={addEveryone}
                  onSelectedChange={(next) => {
                    setMembers(next);
                    setProblem(null);
                  }}
                />
              </div>
            ) : null}
            {choice.error === null ? null : (
              <p className="picker-note picker-error room-form-load-error" role="alert">
                <span>Couldn't load the form: {choice.error}</span>
                <Button variant="link" size="sm" onClick={choice.retry}>
                  Try again
                </Button>
              </p>
            )}
            {problem?.field === "other" ? (
              <p className="picker-note picker-error" role="alert">
                {problem.message}
              </p>
            ) : null}
          </form>
        ) : (
          <div className="room-members-step">
            <PeoplePicker
              candidates={candidates}
              error={choice.error}
              selected={members}
              fixed={[viewerId]}
              limit={NO_LIMIT}
              onSelectedChange={(next) => {
                setMembers(next);
                setProblem(null);
              }}
              onSubmit={create}
              label="Add:"
              placeholder="Type a name"
            />
            {problem?.field === "other" ? (
              <p className="picker-note picker-error" role="alert">
                {problem.message}
              </p>
            ) : null}
          </div>
        )}
      </div>
    </Dialog>
  );
}
