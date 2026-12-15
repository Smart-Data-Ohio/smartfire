import { type FormEvent, useEffect, useId, useRef, useState } from "react";
import type { NotificationSound } from "../../gen/NotificationSound.ts";
import type { NotificationSoundLibrary } from "../../gen/NotificationSoundLibrary.ts";
import { type SoundChange, settings as settingsActions } from "../../sync/settings.ts";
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

function preview(url: string, volume: number): void {
  playSoundFile(url, volume).catch(() => undefined);
}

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

/**
 * A row's volume slider: it moves at once and saves after it rests; a saved value from elsewhere
 * (another tab) replaces it while it isn't being moved.
 */
function VolumeSlider({
  label,
  saved,
  value,
  onValue,
  onSave,
}: {
  readonly label: string;
  readonly saved: number;
  readonly value: number;
  readonly onValue: (volume: number) => void;
  readonly onSave: (volume: number) => void;
}) {
  const id = useId();

  useEffect(() => {
    if (value === saved) {
      return;
    }

    const timer = window.setTimeout(() => onSave(value), VOLUME_SAVE_MS);

    return () => window.clearTimeout(timer);
  }, [value, saved, onSave]);

  return (
    <span className="settings-sound-volume">
      <label htmlFor={id} className="visually-hidden">
        {`Volume for ${label}`}
      </label>
      <input
        id={id}
        type="range"
        min={0}
        max={100}
        step={5}
        value={value}
        onChange={(event) => onValue(Number(event.currentTarget.value))}
      />
      <output htmlFor={id} className="settings-sound-percent text-muted">
        {value}%
      </output>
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
  disabled,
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
  readonly disabled: boolean;
  /** The saved volume, 0–100 percent. */
  readonly volume: number;
  readonly onChoose: () => void;
  readonly onVolume: (volume: number) => void;
  readonly onPreview: (volume: number) => void;
  readonly onDelete?: () => void;
  readonly deleting?: boolean;
}) {
  const [value, setValue] = useState(volume);
  const [seen, setSeen] = useState(volume);

  // A saved value that changed elsewhere replaces the slider's.
  if (seen !== volume) {
    setSeen(volume);
    setValue(volume);
  }

  return (
    <li className="settings-list-row settings-sound-row">
      <label className="settings-sound-choice">
        <input
          type="radio"
          name={group}
          checked={checked}
          disabled={disabled}
          onChange={onChoose}
        />
        <span className="settings-sound-name">{label}</span>
        {checked ? <span className="settings-badge">In use</span> : null}
      </label>
      <VolumeSlider
        label={label}
        saved={volume}
        value={value}
        onValue={setValue}
        onSave={onVolume}
      />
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
            onClick={onDelete}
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
  onAdded,
}: {
  readonly full: boolean;
  readonly onAdded: (library: NotificationSoundLibrary) => void;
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

    if (file === null) {
      return;
    }

    setFields({});
    void track(
      "add",
      uploaded(file)
        .then((signedId) => settingsActions.addNotificationSound(name, signedId))
        .then(
          (library) => {
            onAdded(library);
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
  const [removing, setRemoving] = useState<NotificationSound | null>(null);
  const { busy, track } = useBusy();
  const group = useId();

  useEffect(() => {
    let live = true;

    settingsActions.notificationSounds().then(
      (loaded) => {
        if (live) setLibrary(loaded);
      },
      () => {
        if (live) setFailed(true);
      },
    );

    return () => {
      live = false;
    };
  }, []);

  if (library === null) {
    return failed ? (
      <p className="text-muted">Your notification sounds couldn't load. Reload to try again.</p>
    ) : (
      <p className="text-faint">Loading sounds…</p>
    );
  }

  const applied = (change: SoundChange) => {
    setLibrary(change.library);
    replace(change.settings);
  };

  const choose = (soundId: number | null) => {
    void track("select", settingsActions.selectNotificationSound(soundId)).then(applied, (error) =>
      toastFailure("Couldn't change the sound", error),
    );
  };

  const saveVolume = (sound: NotificationSound, volume: number) => {
    void settingsActions
      .setNotificationSoundVolume(sound.id, volume)
      .then(applied, (error) => toastFailure(`Couldn't change the volume of ${sound.name}`, error));
  };

  const saveChimeVolume = (messageChimeVolume: number) => {
    void settingsActions
      .updateNotifications({ messageChimeVolume })
      .then(replace, (error) => toastFailure("Couldn't change the chime's volume", error));
  };

  const remove = (sound: NotificationSound) => {
    void track(`remove-${sound.id}`, settingsActions.removeNotificationSound(sound.id)).then(
      (change) => {
        applied(change);
        toast({ title: `Deleted ${sound.name}`, tone: "success" });
      },
      (error) => toastFailure(`Couldn't delete ${sound.name}`, error),
    );
  };

  return (
    <div className="settings-exceptions">
      <fieldset className="settings-radios">
        <legend className="settings-label">Sound for new messages</legend>
        <ul className="settings-list settings-sound-list">
          <SoundRow
            group={group}
            label="Built-in chime"
            checked={library.selectedId === null}
            disabled={busy("select")}
            volume={settings.notifications.messageChimeVolume}
            onChoose={() => choose(null)}
            onVolume={saveChimeVolume}
            onPreview={playBuiltInChime}
          />
          {library.sounds.map((sound) => (
            <SoundRow
              key={sound.id}
              group={group}
              label={sound.name}
              checked={library.selectedId === sound.id}
              disabled={busy("select")}
              volume={sound.volume}
              onChoose={() => choose(sound.id)}
              onVolume={(volume) => saveVolume(sound, volume)}
              onPreview={(volume) => preview(sound.audioUrl, volume)}
              onDelete={() => setRemoving(sound)}
              deleting={busy(`remove-${sound.id}`)}
            />
          ))}
        </ul>
      </fieldset>
      <UploadSound
        full={library.sounds.length >= library.capacity}
        onAdded={(next) => setLibrary(next)}
      />
      <Confirm
        ask={
          removing === null
            ? null
            : {
                title: `Delete ${removing.name}?`,
                message:
                  removing.id === library.selectedId
                    ? "New messages will play the built-in chime again."
                    : "You can upload it again later.",
                label: "Delete",
                danger: true,
                run: () => {
                  remove(removing);
                  setRemoving(null);
                },
              }
        }
        onCancel={() => setRemoving(null)}
      />
    </div>
  );
}
