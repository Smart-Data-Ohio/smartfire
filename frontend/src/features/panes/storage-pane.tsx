/** An agent's storage: a file's preview, or a folder's files. */
import { type ReactNode, useCallback, useEffect, useRef, useState } from "react";
import type { StorageAgent } from "../../gen/StorageAgent.ts";
import type { StorageFolder } from "../../gen/StorageFolder.ts";
import { formatFull } from "../../lib/time.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { Dialog } from "../../ui/dialog.tsx";
import { IconButton } from "../../ui/icon-button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { SkeletonReveal } from "../../ui/skeleton.tsx";
import { toast } from "../../ui/toast-store.ts";
import { saveUrl } from "../files/save-file.ts";
import { timeAgo } from "../threads/thread-format.ts";
import { useNow } from "../threads/use-now.ts";
import { formatBytes } from "./files.ts";
import { PaneFrame } from "./pane-frame.tsx";
import { PaneEmpty, PaneError, PaneListSkeleton } from "./pane-states.tsx";
import { openStorage, type StorageLocation, useStorageRevision } from "./pane-store.ts";
import { StoragePreviewBody } from "./storage-preview.tsx";
import {
  baseName,
  crumbs,
  downloadUrl,
  folderEntries,
  formatMebibytes,
  joinPath,
  parentFolder,
  type StorageEntry,
  storageIcon,
} from "./storage.ts";
import "./panes.css";
import "./storage-pane.css";

type Load<T> =
  | { readonly status: "loading" }
  | { readonly status: "error"; readonly message: string }
  | { readonly status: "ready"; readonly value: T };

/** What `read` answers, and a way to read it again. What was loaded stays up meanwhile. */
function useLoad<T>(read: () => Promise<T>, onReady?: (value: T) => void) {
  const [load, setLoad] = useState<Load<T>>({ status: "loading" });
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let live = true;

    read().then(
      (value) => {
        if (!live) return;

        onReady?.(value);
        setLoad({ status: "ready", value });
      },
      (error: Error) => {
        if (live) setLoad({ status: "error", message: error.message });
      },
    );

    return () => {
      live = false;
    };
  }, [read, onReady, attempt]);

  const reload = useCallback(() => {
    setLoad((current) => (current.status === "error" ? { status: "loading" } : current));
    setAttempt((count) => count + 1);
  }, []);

  return { load, reload };
}

function Breadcrumbs({
  agentName,
  location,
}: {
  readonly agentName: string;
  readonly location: StorageLocation;
}) {
  const trail = crumbs(agentName, location);

  return (
    <nav className="storage-crumbs" aria-label="Folder">
      <ol>
        {trail.map((crumb, index) => (
          <li key={crumb.location.path}>
            {index === trail.length - 1 ? (
              <span className="storage-crumb" aria-current="page">
                {crumb.label}
              </span>
            ) : (
              <>
                <button
                  type="button"
                  className="storage-crumb"
                  onClick={() => openStorage(crumb.location)}
                >
                  {crumb.label}
                </button>
                <Icon name="chevron-right" size={12} />
              </>
            )}
          </li>
        ))}
      </ol>
    </nav>
  );
}

interface FrameProps {
  /** Laid out for the dialog, which has its own title and close button. */
  readonly dialog: boolean;
  readonly tools: ReactNode;
  readonly toolbar: ReactNode;
  readonly children: ReactNode;
}

function StorageFrame({ dialog, tools, toolbar, children }: FrameProps) {
  if (!dialog) {
    return (
      <PaneFrame title="Storage" tools={tools} toolbar={toolbar}>
        {children}
      </PaneFrame>
    );
  }

  return (
    <div className="storage-dialog">
      <div className="storage-dialog-bar">
        <div className="storage-dialog-toolbar">{toolbar}</div>
        {tools}
      </div>
      {children}
    </div>
  );
}

/** What a delete is about to remove: a file, or a folder and how many files are in it. */
interface Doomed {
  readonly path: string;
  readonly fileCount: number | null;
}

function DeleteButton({
  agentId,
  doomed,
  small = false,
  onDeleted,
}: {
  readonly agentId: number;
  readonly doomed: Doomed;
  readonly small?: boolean;
  readonly onDeleted: () => void;
}) {
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  const name = baseName(doomed.path);

  const remove = () => {
    setBusy(true);
    actions.storage
      .remove(agentId, doomed.path)
      .then(
        () => {
          setAsking(false);
          onDeleted();
        },
        (error: Error) => {
          toast({
            title: `Couldn't delete ${name}`,
            description: error.message,
            tone: "danger",
          });
        },
      )
      .finally(() => setBusy(false));
  };

  return (
    <>
      <IconButton
        icon="trash"
        size={small ? "sm" : "md"}
        label={small ? `Delete ${name}` : "Delete"}
        tooltipPlacement="bottom"
        onClick={() => setAsking(true)}
      />
      <Dialog
        open={asking}
        onOpenChange={setAsking}
        role="alertdialog"
        size="sm"
        title={`Delete ${name}?`}
        description={
          doomed.fileCount === null
            ? "This can't be undone."
            : `${countFiles(doomed.fileCount)}. This can't be undone.`
        }
        footer={
          <>
            <Button variant="secondary" onClick={() => setAsking(false)} data-autofocus>
              Cancel
            </Button>
            <Button variant="danger" icon="trash" loading={busy} onClick={remove}>
              Delete
            </Button>
          </>
        }
      />
    </>
  );
}

function countFiles(count: number): string {
  return `${count.toLocaleString()} ${count === 1 ? "file" : "files"}`;
}

interface ViewProps {
  readonly agentName: string;
  readonly location: StorageLocation;
  readonly dialog: boolean;
  readonly onAgent: (agent: StorageAgent) => void;
}

function FileView({ agentName, location, dialog, onAgent }: ViewProps) {
  const { agentId, path } = location;
  const now = useNow();

  const read = useCallback(() => actions.storage.preview(agentId, path), [agentId, path]);

  const handleReady = useCallback(
    (reply: Awaited<ReturnType<typeof actions.storage.preview>>) => onAgent(reply.agent),
    [onAgent],
  );

  const { load, reload } = useLoad(read, handleReady);
  const loaded = load.status === "ready" ? load.value : null;
  const name = baseName(path);

  const download = () => {
    if (loaded !== null) {
      saveUrl(downloadUrl(loaded.file), name);
    }
  };

  return (
    <StorageFrame
      dialog={dialog}
      toolbar={<Breadcrumbs agentName={agentName} location={location} />}
      tools={
        loaded === null ? null : (
          <>
            <IconButton
              icon="download"
              label="Download"
              tooltipPlacement="bottom"
              onClick={download}
            />
            {loaded.canWrite ? (
              <DeleteButton
                agentId={agentId}
                doomed={{ path, fileCount: null }}
                onDeleted={() => openStorage({ kind: "folder", agentId, path: parentFolder(path) })}
              />
            ) : null}
          </>
        )
      }
    >
      {load.status === "error" ? (
        <PaneError message={load.message} onRetry={reload} />
      ) : (
        <SkeletonReveal
          loading={loaded === null}
          skeleton={<PaneListSkeleton rows={4} square={20} />}
        >
          {loaded === null ? null : (
            <div className="storage-file">
              <p className="storage-meta">
                <span className="tabular">{formatBytes(loaded.file.sizeBytes)}</span>
                <span aria-hidden="true">·</span>
                <span>{loaded.file.contentType}</span>
                <span aria-hidden="true">·</span>
                <time dateTime={loaded.file.updatedAt} title={formatFull(loaded.file.updatedAt)}>
                  {timeAgo(loaded.file.updatedAt, now)}
                </time>
              </p>
              <StoragePreviewBody preview={loaded.preview} name={name} onDownload={download} />
            </div>
          )}
        </SkeletonReveal>
      )}
    </StorageFrame>
  );
}

function EntryRow({
  agentId,
  entry,
  canWrite,
  now,
  onDeleted,
}: {
  readonly agentId: number;
  readonly entry: StorageEntry;
  readonly canWrite: boolean;
  readonly now: number;
  readonly onDeleted: () => void;
}) {
  const icon = entry.kind === "folder" ? "folder" : storageIcon(entry.file.contentType);

  return (
    <li className="file-row">
      <button
        type="button"
        className="file-row-main storage-entry"
        onClick={() => openStorage({ kind: entry.kind, agentId, path: entry.path })}
      >
        <span className="file-glyph" data-kind={icon} aria-hidden="true">
          <Icon name={icon} size={18} />
        </span>
        <span className="file-row-text">
          <span className="file-row-name">{entry.name}</span>
          <span className="file-row-meta">
            {entry.kind === "folder" ? (
              <>
                <span>{countFiles(entry.fileCount)}</span>
                <span aria-hidden="true">·</span>
                <span className="tabular">{formatBytes(entry.sizeBytes)}</span>
              </>
            ) : (
              <>
                <span className="tabular">{formatBytes(entry.file.sizeBytes)}</span>
                <span aria-hidden="true">·</span>
                <time dateTime={entry.file.updatedAt} title={formatFull(entry.file.updatedAt)}>
                  {timeAgo(entry.file.updatedAt, now)}
                </time>
              </>
            )}
          </span>
        </span>
      </button>
      {canWrite ? (
        <span className="file-row-actions">
          <DeleteButton
            small
            agentId={agentId}
            doomed={{
              path: entry.path,
              fileCount: entry.kind === "folder" ? entry.fileCount : null,
            }}
            onDeleted={onDeleted}
          />
        </span>
      ) : null}
    </li>
  );
}

function UploadButton({
  agentId,
  folder,
  onUploaded,
}: {
  readonly agentId: number;
  readonly folder: string;
  readonly onUploaded: () => void;
}) {
  const inputRef = useRef<HTMLInputElement>(null);
  const [busy, setBusy] = useState(false);

  const upload = async (files: readonly File[]) => {
    setBusy(true);

    for (const file of files) {
      try {
        await actions.storage.upload(agentId, joinPath(folder, file.name), file);
      } catch (error) {
        toast({
          title: `Couldn't upload ${file.name}`,
          description: error instanceof Error ? error.message : String(error),
          tone: "danger",
        });
      }
    }

    setBusy(false);
    onUploaded();
  };

  return (
    <>
      <input
        ref={inputRef}
        type="file"
        multiple
        hidden
        aria-label="Upload files"
        onChange={(event) => {
          const files = [...(event.target.files ?? [])];

          // The same file can be picked again.
          event.target.value = "";

          if (files.length > 0) void upload(files);
        }}
      />
      <IconButton
        icon="plus"
        label="Upload"
        tooltipPlacement="bottom"
        loading={busy}
        onClick={() => inputRef.current?.click()}
      />
    </>
  );
}

function Usage({ usedBytes, quotaBytes }: Pick<StorageFolder, "usedBytes" | "quotaBytes">) {
  const text = `${formatMebibytes(usedBytes)} of ${formatMebibytes(quotaBytes)}`;

  return (
    <div className="storage-usage">
      <meter
        className="storage-meter"
        min={0}
        max={Math.max(quotaBytes, 1)}
        value={Math.min(usedBytes, quotaBytes)}
        aria-label="Storage used"
      />
      <span className="tabular">{text}</span>
    </div>
  );
}

function FolderView({ agentName, location, dialog, onAgent }: ViewProps) {
  const { agentId, path } = location;
  const now = useNow();

  const read = useCallback(() => actions.storage.folder(agentId, path), [agentId, path]);

  const handleReady = useCallback(
    (reply: Awaited<ReturnType<typeof actions.storage.folder>>) => onAgent(reply.agent),
    [onAgent],
  );

  const { load, reload } = useLoad(read, handleReady);
  const loaded = load.status === "ready" ? load.value : null;
  const entries = loaded === null ? [] : folderEntries(loaded.files, path);

  return (
    <StorageFrame
      dialog={dialog}
      toolbar={
        <>
          <Breadcrumbs agentName={agentName} location={location} />
          {loaded === null ? null : (
            <Usage usedBytes={loaded.usedBytes} quotaBytes={loaded.quotaBytes} />
          )}
        </>
      }
      tools={
        loaded === null || !loaded.canWrite ? null : (
          <>
            {loaded.quotaBytes === 0 ? null : (
              <UploadButton agentId={agentId} folder={path} onUploaded={reload} />
            )}
            {path === "" || loaded.files.length === 0 ? null : (
              <DeleteButton
                agentId={agentId}
                doomed={{ path, fileCount: loaded.files.length }}
                onDeleted={() => openStorage({ kind: "folder", agentId, path: parentFolder(path) })}
              />
            )}
          </>
        )
      }
    >
      {load.status === "error" ? (
        <PaneError message={load.message} onRetry={reload} />
      ) : (
        <SkeletonReveal loading={loaded === null} skeleton={<PaneListSkeleton rows={5} />}>
          {loaded === null ? null : entries.length === 0 ? (
            <PaneEmpty icon="folder" title="No files yet." />
          ) : (
            <ul className="file-list" aria-label="Files">
              {entries.map((entry) => (
                <EntryRow
                  key={`${entry.kind}-${entry.path}`}
                  agentId={agentId}
                  entry={entry}
                  canWrite={loaded.canWrite}
                  now={now}
                  onDeleted={reload}
                />
              ))}
            </ul>
          )}
        </SkeletonReveal>
      )}
    </StorageFrame>
  );
}

export function StoragePane({
  location,
  dialog = false,
}: {
  readonly location: StorageLocation;
  readonly dialog?: boolean;
}) {
  const [agent, setAgent] = useState<StorageAgent | null>(null);
  const revision = useStorageRevision();
  const View = location.kind === "file" ? FileView : FolderView;

  return (
    <View
      key={`${location.kind}-${location.agentId}-${location.path}-${revision}`}
      agentName={agent?.id === location.agentId ? agent.name : "Agent"}
      location={location}
      dialog={dialog}
      onAgent={setAgent}
    />
  );
}
