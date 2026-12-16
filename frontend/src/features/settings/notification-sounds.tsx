import { type FormEvent, useEffect, useId, useRef, useState } from "react";
import type { NotificationSound } from "../../gen/NotificationSound.ts";
import type { NotificationSoundLibrary } from "../../gen/NotificationSoundLibrary.ts";
import { useStore } from "../../store/store.ts";
import { settings as settingsActions } from "../../sync/settings.ts";
import { Button } from "../../ui/button.tsx";
import { TextField } from "../../ui/text-field.tsx";
import { toast } from "../../ui/toast-store.ts";
import { SOUND_FILE_TYPES } from "../admin/admin-format.ts";
import { Confirm, uploaded } from "../admin/admin-parts.tsx";
import { playBuiltInChime, playSoundFile } from "../huddle/sounds.ts";
import { fieldError } from "./settings-format.ts";
import { FieldError, fieldsOf, toastFailure, useBusy, useSettings } from "./settings-parts.tsx";

type Fields = Readonly<Record<string, readonly string[]>>;

const FORMATS_HINT = "MP3, Ogg, WAV or audio-only WebM, up to 512 KB.";

/** A file's name without its extension, as a sound's default name. */
function nameFor(file: File): string {
  return file.name.replace(/\.[^.]+$/, "").slice(0, 32);
}

/** The server's messages, in the form's words: the file, the name, then anything else. */
function uploadError(fields: Fields): string | undefined {
  if (fields.audio?.[0] === "isn't an uploaded file") {
    return "Choose an audio file to upload.";
  }

  const other = Object.entries(fields)
    .filter(([key]) => key !== "name" && key !== "audio")
    .flatMap(([, each]) => each);

  if (other.some((message) => message.includes("limit reached"))) {
    return "You already have the most sounds you can keep. Delete one to add another.";
  }

  return (
    fieldError(fields, "audio", "The file") ?? (other.length > 0 ? other.join(" ") : undefined)
  );
}

/** How long a slider rests before its volume saves, so a drag saves once. */
const VOLUME_SAVE_MS = 400;

function VolumeSlider({
  label,
  value,
  onValue,
  disabled,
}: {
  readonly label: string;
  readonly value: number;
  readonly onValue: (volume: number) => void;
  readonly disabled: boolean;
}) {
  const id = useId();

  return (
    <span className="settings-sound-volume">
      <label htmlFor={id} className="visually-hidden">
        {`Volume for ${label}`}
      </label>
      <input
        id={id}
        type="range"
        disabled={disabled}
        aria-valuetext={`${value}%`}
        min={0}
        max={100}
        step={5}
        value={value}
        onChange={(event) => onValue(Number(event.currentTarget.value))}
      />
      <span className="settings-sound-percent text-muted" aria-hidden="true">
        {value}%
      </span>
    </span>
  );
}

/**
 * One choice: its radio and name, an "In use" badge when chosen, its volume, and its actions.
 * Preview plays at the slider's level, saved or not, so sounds can be matched by ear.
 */
function SoundRow({
  group,
  label,
  checked,
  volume,
  onChoose,
  onVolume,
  onPreview,
  onDelete,
  deleting = false,
}: {
  readonly group: string;
  readonly label: string;
  readonly checked: boolean;
  /** The saved volume, 0–100 percent. */
  readonly volume: number;
  readonly onChoose: () => void;
  readonly onVolume: (volume: number) => Promise<void>;
  readonly onPreview: (volume: number) => void;
  readonly onDelete?: (cancel: () => void) => void;
  readonly deleting?: boolean;
}) {
  const [draft, setDraft] = useState<{ volume: number } | null>(null);
  const pending = useRef<{ timer: number; save: () => void } | null>(null);
  const value = draft?.volume ?? volume;

  useEffect(
    () => () => {
      if (pending.current !== null) {
        window.clearTimeout(pending.current.timer);
        pending.current.save();
      }
    },
    [],
  );

  const cancel = () => {
    if (pending.current !== null) window.clearTimeout(pending.current.timer);
    pending.current = null;
    setDraft(null);
  };

  const edit = (volume: number) => {
    if (pending.current !== null) window.clearTimeout(pending.current.timer);

    const next = { volume };

    setDraft(next);

    const save = () => {
      pending.current = null;
      // Only this edit can release its draft, even if a later drag lands on the same value.
      void onVolume(volume).then(() => setDraft((held) => (held === next ? null : held)));
    };

    pending.current = { timer: window.setTimeout(save, VOLUME_SAVE_MS), save };
  };

  return (
    <li className="settings-list-row settings-sound-row">
      <label className="settings-sound-choice">
        <input
          type="radio"
          name={group}
          checked={checked}
          disabled={deleting}
          onChange={onChoose}
        />
        <span className="settings-sound-name">{label}</span>
        {checked ? <span className="settings-badge">In use</span> : null}
      </label>
      <VolumeSlider label={label} value={value} onValue={edit} disabled={deleting} />
      <span className="settings-sound-actions">
        <Button
          variant="ghost"
          size="sm"
          icon="play"
          aria-label={`Preview ${label}`}
          onClick={() => onPreview(value)}
        >
          Preview
        </Button>
        {onDelete === undefined ? null : (
          <Button
            variant="ghost"
            size="sm"
            loading={deleting}
            aria-label={`Delete ${label}`}
            onClick={() => onDelete(cancel)}
          >
            Delete
          </Button>
        )}
      </span>
    </li>
  );
}

/**
 * Uploading: a button opens the file picker, and a chosen file shows a short form to name it
 * (prefilled from the file) and save it.
 */
function UploadSound({
  full,
  onAdd,
}: {
  readonly full: boolean;
  readonly onAdd: (name: string, signedId: string) => Promise<void>;
}) {
  const [file, setFile] = useState<File | null>(null);
  const [name, setName] = useState("");
  const [fields, setFields] = useState<Fields>({});
  const [attempt, setAttempt] = useState(0);
  const picker = useRef<HTMLInputElement | null>(null);
  const { busy, track } = useBusy();

  const reset = () => {
    setFile(null);
    setName("");
    setFields({});
  };

  const submit = (event: FormEvent) => {
    event.preventDefault();

    if (file === null || busy("add")) {
      return;
    }

    setFields({});
    void track(
      "add",
      uploaded(file)
        .then((signedId) => onAdd(name, signedId))
        .then(
          () => {
            reset();
            toast({ title: "Sound added", tone: "success" });
          },
          (error: Error) => {
            const named = fieldsOf(error);

            if (Object.keys(named).length > 0) {
              setFields(named);
              setAttempt((count) => count + 1);
            } else {
              toastFailure("Couldn't add the sound", error);
            }
          },
        ),
    );
  };

  return (
    <>
      <input
        ref={picker}
        type="file"
        accept={SOUND_FILE_TYPES}
        hidden
        tabIndex={-1}
        aria-hidden="true"
        onChange={(event) => {
          const chosen = event.target.files?.[0] ?? null;

          event.target.value = "";

          if (chosen !== null) {
            setFile(chosen);
            setName(nameFor(chosen));
            setFields({});
          }
        }}
      />
      {file === null ? (
        <div className="settings-field">
          <div className="settings-actions">
            <Button
              variant="secondary"
              size="sm"
              icon="cloud-upload"
              disabled={full}
              onClick={() => picker.current?.click()}
            >
              Upload a sound…
            </Button>
          </div>
          <p className="settings-hint text-faint">
            {full
              ? "You have the most sounds you can keep. Delete one to add another."
              : FORMATS_HINT}
          </p>
        </div>
      ) : (
        <form className="settings-form" onSubmit={submit} aria-label="Name the new sound">
          <TextField
            label="Name"
            hint={file.name}
            value={name}
            maxLength={32}
            autoFocus
            error={fieldError(fields, "name", "The name")}
            attempt={attempt}
            onChange={(event) => setName(event.target.value)}
          />
          <FieldError message={uploadError(fields)} />
          <div className="settings-actions">
            <Button
              type="submit"
              variant="primary"
              size="sm"
              loading={busy("add")}
              disabled={busy("add")}
            >
              Save sound
            </Button>
            <Button variant="ghost" size="sm" disabled={busy("add")} onClick={reset}>
              Cancel
            </Button>
          </div>
        </form>
      )}
    </>
  );
}

/**
 * Which sound plays for a new message: the built-in chime or one of the person's own uploads,
 * each with a preview, plus uploading another. Choosing saves at once.
 */
export function NotificationSounds() {
  const { settings, replace } = useSettings();
  const [library, setLibrary] = useState<NotificationSoundLibrary | null>(null);
  const [failed, setFailed] = useState(false);

  const [removing, setRemoving] = useState<{ sound: NotificationSound; cancel: () => void } | null>(
    null,
  );

  const preferences =
    useStore((state) => state.sidebar.notificationPreferences) ?? settings.notifications;

  const { messageSoundUrl, messageSoundVolume, messageChimeVolume } = preferences;
  const lastChimeVolume = useRef(messageChimeVolume);
  const { busy, track } = useBusy();
  const group = useId();
  const preview = useRef<AbortController | null>(null);
  const sequence = useRef(0);
  const applied = useRef<{ sequence: number; library: NotificationSoundLibrary } | null>(null);

  useEffect(() => () => preview.current?.abort(), []);

  useEffect(() => {
    if (failed) return;

    const previous = applied.current?.library;
    const selected = previous?.sounds.find((sound) => sound.id === previous.selectedId);

    if (
      previous !== undefined &&
      (selected?.audioUrl ?? null) === messageSoundUrl &&
      (selected?.volume ?? 100) === messageSoundVolume &&
      lastChimeVolume.current === messageChimeVolume
    )
      return;

    let live = true;
    const request = sequence.current;

    settingsActions.notificationSounds().then(
      (loaded) => {
        if (!live || request !== sequence.current) return;
        lastChimeVolume.current = messageChimeVolume;
        applied.current = { sequence: request, library: loaded };
        setLibrary(loaded);
      },
      () => {
        if (live && request === sequence.current) setFailed(true);
      },
    );

    return () => {
      live = false;
    };
  }, [failed, messageSoundUrl, messageSoundVolume, messageChimeVolume]);

  const retry = failed ? (
    <div role="alert" className="settings-actions">
      <span className="text-muted">Your notification sounds couldn't load.</span>
      <Button variant="secondary" size="sm" onClick={() => setFailed(false)}>
        Retry
      </Button>
    </div>
  ) : null;

  if (library === null) {
    return retry ?? <p className="text-faint">Loading sounds…</p>;
  }

  const playPreview = (label: string, url: string | null, volume: number) => {
    preview.current?.abort();
    const controller = new AbortController();

    preview.current = controller;

    if (url === null) {
      playBuiltInChime(volume, controller.signal);
    } else {
      playSoundFile(url, volume, controller.signal).catch((error: Error) => {
        if (!controller.signal.aborted && error.name !== "AbortError") {
          toast({ title: `Couldn't play ${label}`, tone: "danger" });
        }
      });
    }
  };

  const apply = async (write: Promise<NotificationSoundLibrary>) => {
    const request = ++sequence.current;
    const next = await write;

    if (applied.current !== null && request < applied.current.sequence) return;

    const previous = applied.current?.library ?? library;

    applied.current = { sequence: request, library: next };
    setLibrary(next);

    // The write already succeeded. A failed refresh must leave the new library in place.
    const before = previous.sounds.find((sound) => sound.id === previous.selectedId);
    const after = next.sounds.find((sound) => sound.id === next.selectedId);

    if (before?.id !== after?.id || before?.volume !== after?.volume) {
      settingsActions.load().then(replace, () => undefined);
    }
  };

  const choose = (soundId: number | null) => {
    void track("select", apply(settingsActions.selectNotificationSound(soundId))).catch((error) =>
      toastFailure("Couldn't change the sound", error),
    );
  };

  const saveVolume = async (sound: NotificationSound, volume: number) => {
    // Deleting a row also unmounts its slider. There is nothing left to save in that case.
    if (
      applied.current !== null &&
      !applied.current.library.sounds.some((each) => each.id === sound.id)
    ) {
      return;
    }

    await apply(settingsActions.setNotificationSoundVolume(sound.id, volume)).catch((error) =>
      toastFailure(`Couldn't change the volume of ${sound.name}`, error),
    );
  };

  const saveChimeVolume = (messageChimeVolume: number) =>
    settingsActions
      .updateNotifications({ messageChimeVolume })
      .then(replace, (error) => toastFailure("Couldn't change the chime's volume", error));

  const remove = (sound: NotificationSound) => {
    void track(`remove-${sound.id}`, apply(settingsActions.removeNotificationSound(sound.id))).then(
      () => toast({ title: `Deleted ${sound.name}`, tone: "success" }),
      (error) => toastFailure(`Couldn't delete ${sound.name}`, error),
    );
  };

  return (
    <div className="settings-exceptions">
      {retry}
      <fieldset className="settings-radios" aria-busy={busy("select")}>
        <legend className="settings-label">Sound for new messages</legend>
        <ul className="settings-list settings-sound-list">
          <SoundRow
            group={group}
            label="Built-in chime"
            checked={library.selectedId === null}
            volume={messageChimeVolume}
            onChoose={() => choose(null)}
            onVolume={saveChimeVolume}
            onPreview={(volume) => playPreview("Built-in chime", null, volume)}
          />
          {library.sounds.map((sound) => (
            <SoundRow
              key={sound.id}
              group={group}
              label={sound.name}
              checked={library.selectedId === sound.id}
              volume={sound.volume}
              onChoose={() => choose(sound.id)}
              onVolume={(volume) => saveVolume(sound, volume)}
              onPreview={(volume) => playPreview(sound.name, sound.audioUrl, volume)}
              onDelete={(cancel) => setRemoving({ sound, cancel })}
              deleting={busy(`remove-${sound.id}`)}
            />
          ))}
        </ul>
      </fieldset>
      <UploadSound
        full={library.sounds.length >= library.capacity}
        onAdd={(name, signedId) => apply(settingsActions.addNotificationSound(name, signedId))}
      />
      <Confirm
        ask={
          removing === null
            ? null
            : {
                title: `Delete ${removing.sound.name}?`,
                message:
                  removing.sound.id === library.selectedId
                    ? "New messages will play the built-in chime again."
                    : "You can upload it again later.",
                label: "Delete",
                danger: true,
                run: () => {
                  removing.cancel();
                  remove(removing.sound);
                  setRemoving(null);
                },
              }
        }
        onCancel={() => setRemoving(null)}
      />
    </div>
  );
}
