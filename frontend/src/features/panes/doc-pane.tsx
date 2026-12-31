/**
 * Shared versioned Channel Doc side pane: rendered view, Markdown editor with live update and
 * optimistic-lock conflict handling, and append-only version history with restore.
 */

import {
  type KeyboardEvent as ReactKeyboardEvent,
  use,
  useCallback,
  useEffect,
  useRef,
  useState,
} from "react";
import type { RoomDoc } from "../../gen/RoomDoc.ts";
import type { RoomDocAuthor } from "../../gen/RoomDocAuthor.ts";
import type { RoomDocUpdated } from "../../gen/RoomDocUpdated.ts";
import type { RoomDocVersion } from "../../gen/RoomDocVersion.ts";
import { formatFull } from "../../lib/time.ts";
import { acquireAutoReloadBlocker } from "../../service-worker/auto-update.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { IconButton } from "../../ui/icon-button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { SkeletonReveal } from "../../ui/skeleton.tsx";
import { Tooltip } from "../../ui/tooltip.tsx";
import { BodyHtml } from "../messages/body-html.tsx";
import { timeAgo } from "../threads/thread-format.ts";
import { useNow } from "../threads/use-now.ts";
import { PaneChromeContext, PaneFrame, RoomName } from "./pane-frame.tsx";
import { PaneEmpty, PaneError, PaneListSkeleton } from "./pane-states.tsx";
import "./doc-pane.css";

const BUDGET_WARN_RATIO = 0.8;

const HISTORY_PAGE_LIMIT = 20;

const utf8Encoder = new TextEncoder();

type LoadState =
  | { readonly status: "loading" }
  | { readonly status: "error"; readonly message: string }
  | { readonly status: "ready"; readonly doc: RoomDoc };

type PaneMode =
  | { readonly kind: "view" }
  | {
      readonly kind: "edit";
      readonly initialBody: string;
      readonly draft: string;
      readonly baseVersion: number;
      readonly editSession: number;
      readonly saving: boolean;
      readonly error: string | null;
      readonly conflict: RoomDoc | null;
      readonly showConflictPreview: boolean;
      readonly liveUpdate: RoomDocUpdated | null;
      readonly confirmReload: boolean;
    }
  | {
      readonly kind: "history";
      readonly status: "loading" | "ready" | "error";
      readonly versions: readonly RoomDocVersion[];
      readonly hasMore: boolean;
      readonly nextBeforeVersion: number | null;
      readonly loadingMore: boolean;
      readonly selectedVersion: number | null;
      readonly error: string | null;
    };

/** Normalized UTF-8 byte count matching the server's 64 KiB limit. */
export function docByteLength(text: string): number {
  const normalized = text.replaceAll("\r\n", "\n").replaceAll("\r", "\n");

  return utf8Encoder.encode(normalized).length;
}

/** Merges a shared `room_doc.updated` broadcast into a viewer's doc while preserving `canEdit`. */
export function applyRoomDocUpdate(current: RoomDoc, update: RoomDocUpdated): RoomDoc {
  if (update.roomId !== current.roomId || update.version <= current.version) {
    return current;
  }

  return {
    ...current,
    body: update.body,
    bodyHtml: update.bodyHtml,
    version: update.version,
    updatedBy: update.updatedBy,
    updatedAt: update.updatedAt,
  };
}

/** Merges a server-fetched doc without rolling back a newer same-room version already held. */
export function mergeRoomDoc(current: RoomDoc, fetched: RoomDoc): RoomDoc {
  if (current.roomId !== fetched.roomId || fetched.version >= current.version) {
    return fetched;
  }

  return {
    ...current,
    canEdit: fetched.canEdit,
    maxBytes: fetched.maxBytes,
  };
}

function advanceEditNotice(current: PaneMode, update: RoomDocUpdated): PaneMode {
  if (current.kind !== "edit") {
    return current;
  }

  const latestKnown = Math.max(
    current.baseVersion,
    current.conflict?.version ?? 0,
    current.liveUpdate?.version ?? 0,
  );

  if (update.version <= latestKnown) {
    return current;
  }

  if (current.conflict !== null) {
    return {
      ...current,
      conflict: {
        ...current.conflict,
        body: update.body,
        bodyHtml: update.bodyHtml,
        version: update.version,
        updatedBy: update.updatedBy,
        updatedAt: update.updatedAt,
      },
      liveUpdate: null,
      confirmReload: false,
    };
  }

  return {
    ...current,
    liveUpdate: update,
    confirmReload: false,
  };
}

function isBlankDoc(body: string, bodyHtml: string): boolean {
  return body.trim() === "" || bodyHtml === "";
}

function formatUpdateNotice(version: number, author: RoomDocAuthor | null): string {
  return author === null ? `Updated to v${version}` : `Updated to v${version} by ${author.name}`;
}

function ReloadActions({
  label,
  confirming,
  onRequest,
  onKeep,
  onDiscard,
}: {
  readonly label: string;
  readonly confirming: boolean;
  readonly onRequest: () => void;
  readonly onKeep: () => void;
  readonly onDiscard: () => void;
}) {
  if (confirming) {
    return (
      <>
        <Button variant="ghost" size="sm" onClick={onKeep}>
          Keep draft
        </Button>
        <Button variant="secondary" size="sm" onClick={onDiscard}>
          Discard draft
        </Button>
      </>
    );
  }

  return (
    <Button variant="secondary" size="sm" onClick={onRequest}>
      {label}
    </Button>
  );
}

function DocMeta({ doc, now }: { readonly doc: RoomDoc; readonly now: number }) {
  if (doc.version === 0) {
    return null;
  }

  return (
    <div className="doc-pane-meta">
      <span className="doc-pane-version">v{doc.version}</span>
      {doc.updatedBy === null ? null : (
        <>
          <span aria-hidden="true">·</span>
          <span>{doc.updatedBy.name}</span>
        </>
      )}
      {doc.updatedAt === null ? null : (
        <>
          <span aria-hidden="true">·</span>
          <Tooltip content={formatFull(doc.updatedAt)} describe={false}>
            <time dateTime={doc.updatedAt} tabIndex={-1}>
              {timeAgo(doc.updatedAt, now)}
            </time>
          </Tooltip>
        </>
      )}
    </div>
  );
}

export function DocPane({ roomId }: { readonly roomId: number }) {
  const now = useNow();
  const { registerEscape } = use(PaneChromeContext);
  const [load, setLoad] = useState<LoadState>({ status: "loading" });
  const [mode, setMode] = useState<PaneMode>({ kind: "view" });
  const activeRoomIdRef = useRef(roomId);
  const requestIdRef = useRef(0);
  const historyRequestIdRef = useRef(0);
  const saveRequestIdRef = useRef(0);
  const editSessionRef = useRef(0);
  const pendingUpdateRef = useRef<RoomDocUpdated | null>(null);
  const editorRef = useRef<HTMLTextAreaElement | null>(null);

  activeRoomIdRef.current = roomId;

  const exitToView = useCallback(() => {
    historyRequestIdRef.current += 1;
    saveRequestIdRef.current += 1;
    setMode({ kind: "view" });
  }, []);

  const enterEdit = useCallback((draft: string, baseVersion: number) => {
    historyRequestIdRef.current += 1;
    saveRequestIdRef.current += 1;
    editSessionRef.current += 1;
    setMode({
      kind: "edit",
      initialBody: draft,
      draft,
      baseVersion,
      editSession: editSessionRef.current,
      saving: false,
      error: null,
      conflict: null,
      showConflictPreview: false,
      liveUpdate: null,
      confirmReload: false,
    });
  }, []);

  const loadDoc = useCallback(
    (quiet: boolean) => {
      const reqId = requestIdRef.current + 1;

      requestIdRef.current = reqId;

      if (!quiet) {
        setLoad({ status: "loading" });
      }

      actions.roomDoc.read(roomId).then(
        (fetched) => {
          if (requestIdRef.current !== reqId || activeRoomIdRef.current !== roomId) {
            return;
          }

          const pending = pendingUpdateRef.current;

          const reconciled =
            pending !== null && pending.roomId === fetched.roomId
              ? applyRoomDocUpdate(fetched, pending)
              : fetched;

          if (
            pending === null ||
            pending.roomId !== roomId ||
            reconciled.version > pending.version
          ) {
            pendingUpdateRef.current = {
              roomId: reconciled.roomId,
              version: reconciled.version,
              body: reconciled.body,
              bodyHtml: reconciled.bodyHtml,
              updatedBy: reconciled.updatedBy,
              updatedAt: reconciled.updatedAt,
            };
          }

          setLoad((current) => ({
            status: "ready",
            doc: current.status === "ready" ? mergeRoomDoc(current.doc, reconciled) : reconciled,
          }));

          setMode((current) =>
            advanceEditNotice(current, {
              roomId: reconciled.roomId,
              version: reconciled.version,
              body: reconciled.body,
              bodyHtml: reconciled.bodyHtml,
              updatedBy: reconciled.updatedBy,
              updatedAt: reconciled.updatedAt,
            }),
          );
        },
        (error: Error) => {
          if (requestIdRef.current !== reqId || activeRoomIdRef.current !== roomId) {
            return;
          }

          setLoad((current) =>
            quiet && current.status === "ready"
              ? current
              : { status: "error", message: error.message },
          );
        },
      );
    },
    [roomId],
  );

  // Initial load and cancellation of any in-flight history/save calls when room changes.
  useEffect(() => {
    historyRequestIdRef.current += 1;
    saveRequestIdRef.current += 1;
    pendingUpdateRef.current = null;
    setMode({ kind: "view" });
    loadDoc(false);
  }, [loadDoc]);

  // Live sync subscription: View updates immediately; Edit never clobbers the textarea.
  useEffect(() => {
    return actions.roomDoc.watch(
      roomId,
      (update) => {
        if (update.roomId !== roomId) {
          return;
        }

        const held = pendingUpdateRef.current;

        if (held === null || held.roomId !== roomId || update.version > held.version) {
          pendingUpdateRef.current = update;
        }

        setLoad((current) =>
          current.status === "ready"
            ? { status: "ready", doc: applyRoomDocUpdate(current.doc, update) }
            : current,
        );
        setMode((current) => advanceEditNotice(current, update));
      },
      () => {
        loadDoc(true);
      },
    );
  }, [roomId, loadDoc]);

  // Focus the textarea whenever entering Edit (Edit, Create doc, Restore, Load latest).
  const editSession = mode.kind === "edit" ? mode.editSession : null;

  useEffect(() => {
    if (editSession !== null) {
      editorRef.current?.focus();
    }
  }, [editSession]);

  // Delegate unhandled Escape from RightPane so dirty/saving drafts can't be discarded when focus
  // leaves the textarea, History and clean Edit step back to View when focus is in the pane, and
  // Call View / outside controls keep their own Escape handling.
  const modeKind = mode.kind;
  const editDirty = mode.kind === "edit" && mode.draft !== mode.initialBody;
  const editSaving = mode.kind === "edit" && mode.saving;
  const editUnsaved = editDirty || editSaving;

  // A reload would drop the draft: it lives only in this pane.
  useEffect(() => (editUnsaved ? acquireAutoReloadBlocker() : undefined), [editUnsaved]);

  useEffect(() => {
    if (modeKind === "view" || registerEscape === undefined) {
      return;
    }

    return registerEscape((event) => {
      const target = event.target instanceof Element ? event.target : null;

      if (target?.closest(".call-view, .app-main-dock") != null) {
        return "ignore";
      }

      if (editDirty || editSaving) {
        return "block";
      }

      const inPane =
        target === null ||
        target === document.body ||
        target.closest("aside.right-pane, .pane-frame") !== null;

      if (!inPane) {
        return "pass";
      }

      exitToView();

      return "handled";
    });
  }, [modeKind, editDirty, editSaving, exitToView, registerEscape]);

  const openHistory = () => {
    const reqId = historyRequestIdRef.current + 1;
    const targetRoomId = roomId;

    historyRequestIdRef.current = reqId;
    setMode({
      kind: "history",
      status: "loading",
      versions: [],
      hasMore: false,
      nextBeforeVersion: null,
      loadingMore: false,
      selectedVersion: null,
      error: null,
    });

    actions.roomDoc.versions(targetRoomId, { limit: HISTORY_PAGE_LIMIT }).then(
      (page) => {
        if (historyRequestIdRef.current !== reqId || activeRoomIdRef.current !== targetRoomId) {
          return;
        }

        setMode({
          kind: "history",
          status: "ready",
          versions: page.versions,
          hasMore: page.hasMore,
          nextBeforeVersion: page.nextBeforeVersion,
          loadingMore: false,
          selectedVersion: page.versions[0]?.version ?? null,
          error: null,
        });
      },
      (error: Error) => {
        if (historyRequestIdRef.current !== reqId || activeRoomIdRef.current !== targetRoomId) {
          return;
        }

        setMode({
          kind: "history",
          status: "error",
          versions: [],
          hasMore: false,
          nextBeforeVersion: null,
          loadingMore: false,
          selectedVersion: null,
          error: error.message,
        });
      },
    );
  };

  const loadMoreHistory = () => {
    if (
      mode.kind !== "history" ||
      mode.status !== "ready" ||
      mode.loadingMore ||
      mode.nextBeforeVersion === null
    ) {
      return;
    }

    const reqId = historyRequestIdRef.current;
    const targetRoomId = roomId;
    const beforeVersion = mode.nextBeforeVersion;

    setMode((current) =>
      current.kind === "history" ? { ...current, loadingMore: true, error: null } : current,
    );

    actions.roomDoc.versions(targetRoomId, { beforeVersion, limit: HISTORY_PAGE_LIMIT }).then(
      (page) => {
        if (historyRequestIdRef.current !== reqId || activeRoomIdRef.current !== targetRoomId) {
          return;
        }

        setMode((current) => {
          if (current.kind !== "history") {
            return current;
          }

          const seen = new Set(current.versions.map((v) => v.version));

          const merged = [
            ...current.versions,
            ...page.versions.filter((v) => !seen.has(v.version)),
          ];

          return {
            ...current,
            versions: merged,
            hasMore: page.hasMore,
            nextBeforeVersion: page.nextBeforeVersion,
            loadingMore: false,
          };
        });
      },
      (error: Error) => {
        if (historyRequestIdRef.current !== reqId || activeRoomIdRef.current !== targetRoomId) {
          return;
        }

        setMode((current) =>
          current.kind === "history"
            ? { ...current, loadingMore: false, error: error.message }
            : current,
        );
      },
    );
  };

  const saveEdit = () => {
    if (load.status !== "ready" || mode.kind !== "edit" || mode.saving) {
      return;
    }

    const bytes = docByteLength(mode.draft);

    if (bytes > load.doc.maxBytes) {
      return;
    }

    const targetBaseVersion = mode.conflict?.version ?? mode.baseVersion;
    const draft = mode.draft;
    const targetRoomId = roomId;
    const saveId = saveRequestIdRef.current + 1;

    saveRequestIdRef.current = saveId;
    setMode((current) =>
      current.kind === "edit"
        ? { ...current, saving: true, error: null, confirmReload: false }
        : current,
    );

    actions.roomDoc.update(targetRoomId, draft, targetBaseVersion).then(
      (outcome) => {
        if (saveRequestIdRef.current !== saveId || activeRoomIdRef.current !== targetRoomId) {
          return;
        }

        const pending = pendingUpdateRef.current;

        const reconciled =
          pending !== null && pending.roomId === outcome.doc.roomId
            ? applyRoomDocUpdate(outcome.doc, pending)
            : outcome.doc;

        setLoad((current) => ({
          status: "ready",
          doc: current.status === "ready" ? mergeRoomDoc(current.doc, reconciled) : reconciled,
        }));

        if (outcome.kind === "saved") {
          setMode({ kind: "view" });

          return;
        }

        // HTTP 409 conflict: preserve unsaved draft and surface latest server doc without rolling
        // back a newer version already learned from live sync or resync.
        setMode((current) => {
          if (current.kind !== "edit") {
            return current;
          }

          let latest =
            current.conflict !== null ? mergeRoomDoc(current.conflict, reconciled) : reconciled;

          if (current.liveUpdate !== null) {
            latest = applyRoomDocUpdate(latest, current.liveUpdate);
          }

          return {
            ...current,
            saving: false,
            conflict: latest,
            liveUpdate: null,
            error: null,
            confirmReload: false,
          };
        });
      },
      (error: Error) => {
        if (saveRequestIdRef.current !== saveId || activeRoomIdRef.current !== targetRoomId) {
          return;
        }

        setMode((current) =>
          current.kind === "edit" ? { ...current, saving: false, error: error.message } : current,
        );
      },
    );
  };

  const requestReload = (latest: { readonly body: string; readonly version: number }) => {
    if (mode.kind !== "edit") {
      return;
    }

    if (mode.draft !== mode.initialBody && !mode.confirmReload) {
      setMode((current) =>
        current.kind === "edit" ? { ...current, confirmReload: true } : current,
      );

      return;
    }

    enterEdit(latest.body, latest.version);
  };

  const onEditorKeyDown = (event: ReactKeyboardEvent<HTMLTextAreaElement>) => {
    if ((event.metaKey || event.ctrlKey) && event.key === "Enter") {
      event.preventDefault();
      saveEdit();

      return;
    }

    if (
      event.key === "Escape" &&
      !event.defaultPrevented &&
      !event.nativeEvent.isComposing &&
      !editDirty &&
      !editSaving &&
      document.querySelector("dialog[open]") === null
    ) {
      event.preventDefault();
      exitToView();
    }
  };

  const readyDoc = load.status === "ready" ? load.doc : null;
  const editBytes = mode.kind === "edit" ? docByteLength(mode.draft) : 0;

  const historyHeadVersion =
    mode.kind === "history" ? (mode.versions[0]?.version ?? readyDoc?.version ?? 0) : 0;

  const overLimit = readyDoc !== null && mode.kind === "edit" && editBytes > readyDoc.maxBytes;

  const showBudget =
    readyDoc !== null &&
    mode.kind === "edit" &&
    editBytes >= Math.floor(readyDoc.maxBytes * BUDGET_WARN_RATIO);

  const tools =
    readyDoc === null ? undefined : mode.kind === "view" ? (
      <>
        {readyDoc.version > 0 ? (
          <IconButton
            icon="clock"
            label="History"
            tooltipPlacement="bottom"
            onClick={openHistory}
          />
        ) : null}
        {readyDoc.canEdit && (readyDoc.version > 0 || readyDoc.body !== "") ? (
          <IconButton
            icon="square-pen"
            label="Edit"
            tooltipPlacement="bottom"
            onClick={() => enterEdit(readyDoc.body, readyDoc.version)}
          />
        ) : null}
      </>
    ) : mode.kind === "history" ? (
      <Button variant="ghost" size="sm" onClick={exitToView}>
        Back
      </Button>
    ) : undefined;

  const footer =
    readyDoc !== null && mode.kind === "edit" ? (
      <div className="doc-pane-editor-bar">
        {showBudget ? (
          <span className="doc-pane-budget" data-over={overLimit || undefined}>
            {editBytes.toLocaleString()} / {readyDoc.maxBytes.toLocaleString()} bytes
          </span>
        ) : null}
        <div className="doc-pane-actions">
          <Button variant="ghost" size="sm" disabled={mode.saving} onClick={exitToView}>
            Cancel
          </Button>
          <Button
            variant="primary"
            size="sm"
            loading={mode.saving}
            disabled={overLimit}
            onClick={saveEdit}
          >
            {mode.conflict === null ? "Save" : `Save onto v${mode.conflict.version}`}
          </Button>
        </div>
      </div>
    ) : undefined;

  return (
    <PaneFrame
      title={mode.kind === "history" ? "Doc history" : "Doc"}
      subtitle={<RoomName roomId={roomId} />}
      tools={tools}
      footer={footer}
    >
      {load.status === "error" ? (
        <PaneError message="The doc couldn't be loaded." onRetry={() => loadDoc(false)} />
      ) : (
        <SkeletonReveal
          loading={load.status === "loading"}
          skeleton={<PaneListSkeleton rows={4} square={20} />}
        >
          {readyDoc === null ? null : mode.kind === "view" ? (
            readyDoc.version === 0 && readyDoc.body.trim() === "" ? (
              <PaneEmpty icon="file-text" title="No doc yet.">
                {readyDoc.canEdit ? (
                  <Button
                    variant="primary"
                    size="sm"
                    onClick={() => enterEdit("", readyDoc.version)}
                  >
                    Create doc
                  </Button>
                ) : null}
              </PaneEmpty>
            ) : (
              <div className="doc-pane">
                <DocMeta doc={readyDoc} now={now} />
                {isBlankDoc(readyDoc.body, readyDoc.bodyHtml) ? (
                  <p className="doc-history-empty-body">Empty doc.</p>
                ) : (
                  <BodyHtml html={readyDoc.bodyHtml} className="doc-pane-body message-body" />
                )}
              </div>
            )
          ) : mode.kind === "edit" ? (
            <div className="doc-pane">
              {mode.conflict !== null ? (
                <div className="doc-pane-banner" data-tone="danger" role="alert">
                  <div className="doc-pane-banner-row">
                    <span>
                      {formatUpdateNotice(mode.conflict.version, mode.conflict.updatedBy)}
                    </span>
                    <div className="doc-pane-banner-actions">
                      <Button
                        variant="ghost"
                        size="sm"
                        onClick={() =>
                          setMode((current) =>
                            current.kind === "edit"
                              ? { ...current, showConflictPreview: !current.showConflictPreview }
                              : current,
                          )
                        }
                      >
                        {mode.showConflictPreview ? "Hide latest" : "View latest"}
                      </Button>
                      <ReloadActions
                        label="Load latest"
                        confirming={mode.confirmReload}
                        onRequest={() => {
                          const latest = mode.conflict;

                          if (latest !== null) requestReload(latest);
                        }}
                        onKeep={() =>
                          setMode((current) =>
                            current.kind === "edit"
                              ? { ...current, confirmReload: false }
                              : current,
                          )
                        }
                        onDiscard={() => {
                          const latest = mode.conflict;

                          if (latest !== null) enterEdit(latest.body, latest.version);
                        }}
                      />
                    </div>
                  </div>
                  {mode.showConflictPreview ? (
                    <div className="doc-pane-conflict-preview">
                      {isBlankDoc(mode.conflict.body, mode.conflict.bodyHtml) ? (
                        <p className="doc-history-empty-body">Empty doc.</p>
                      ) : (
                        <BodyHtml
                          html={mode.conflict.bodyHtml}
                          className="doc-pane-body message-body"
                        />
                      )}
                    </div>
                  ) : null}
                </div>
              ) : !mode.saving && mode.liveUpdate !== null ? (
                <div className="doc-pane-banner" role="status">
                  <div className="doc-pane-banner-row">
                    <span>
                      {formatUpdateNotice(mode.liveUpdate.version, mode.liveUpdate.updatedBy)}
                    </span>
                    <div className="doc-pane-banner-actions">
                      <ReloadActions
                        label="Reload"
                        confirming={mode.confirmReload}
                        onRequest={() => {
                          const latest = mode.liveUpdate;

                          if (latest !== null) requestReload(latest);
                        }}
                        onKeep={() =>
                          setMode((current) =>
                            current.kind === "edit"
                              ? { ...current, confirmReload: false }
                              : current,
                          )
                        }
                        onDiscard={() => {
                          const latest = mode.liveUpdate;

                          if (latest !== null) enterEdit(latest.body, latest.version);
                        }}
                      />
                    </div>
                  </div>
                </div>
              ) : null}

              <div className="doc-pane-editor-wrap">
                <textarea
                  ref={editorRef}
                  className="doc-pane-editor"
                  aria-label="Channel doc"
                  data-pane-autofocus
                  value={mode.draft}
                  disabled={mode.saving}
                  onChange={(event) => {
                    const nextDraft = event.target.value;

                    setMode((current) =>
                      current.kind === "edit"
                        ? { ...current, draft: nextDraft, error: null, confirmReload: false }
                        : current,
                    );
                  }}
                  onKeyDown={onEditorKeyDown}
                />
                {mode.error === null ? null : (
                  <p className="doc-pane-error" role="alert">
                    {mode.error}
                  </p>
                )}
              </div>
            </div>
          ) : mode.status === "error" ? (
            <PaneError
              message={mode.error ?? "History couldn't be loaded."}
              onRetry={openHistory}
            />
          ) : (
            <SkeletonReveal
              loading={mode.status === "loading"}
              skeleton={<PaneListSkeleton rows={4} square={20} />}
            >
              {mode.versions.length === 0 ? (
                <PaneEmpty icon="clock" title="No history yet." />
              ) : (
                <>
                  <ul className="doc-history" aria-label="Doc versions">
                    {mode.versions.map((entry) => {
                      const expanded = mode.selectedVersion === entry.version;

                      return (
                        <li key={entry.version} className="doc-history-item">
                          <button
                            type="button"
                            className="doc-history-trigger"
                            aria-expanded={expanded}
                            onClick={() =>
                              setMode((current) =>
                                current.kind === "history"
                                  ? {
                                      ...current,
                                      selectedVersion: expanded ? null : entry.version,
                                    }
                                  : current,
                              )
                            }
                          >
                            <span className="doc-history-summary">
                              <span className="doc-pane-version">v{entry.version}</span>
                              {entry.author === null ? null : (
                                <>
                                  <span aria-hidden="true">·</span>
                                  <span>{entry.author.name}</span>
                                </>
                              )}
                              <span aria-hidden="true">·</span>
                              <time dateTime={entry.createdAt}>
                                {timeAgo(entry.createdAt, now)}
                              </time>
                            </span>
                            <Icon name={expanded ? "chevron-down" : "chevron-right"} size={14} />
                          </button>
                          {expanded ? (
                            <div className="doc-history-preview">
                              {isBlankDoc(entry.body, entry.bodyHtml) ? (
                                <p className="doc-history-empty-body">Empty doc.</p>
                              ) : (
                                <BodyHtml
                                  html={entry.bodyHtml}
                                  className="doc-pane-body message-body"
                                />
                              )}
                              {readyDoc.canEdit ? (
                                <div>
                                  <Button
                                    variant="secondary"
                                    size="sm"
                                    icon="rotate-ccw"
                                    onClick={() => enterEdit(entry.body, historyHeadVersion)}
                                  >
                                    Restore in editor
                                  </Button>
                                </div>
                              ) : null}
                            </div>
                          ) : null}
                        </li>
                      );
                    })}
                  </ul>
                  {mode.hasMore ? (
                    <div className="doc-history-more">
                      <Button
                        variant="secondary"
                        size="sm"
                        loading={mode.loadingMore}
                        onClick={loadMoreHistory}
                      >
                        Load more
                      </Button>
                    </div>
                  ) : null}
                  {mode.error === null ? null : (
                    <p className="doc-pane-error" role="alert">
                      {mode.error}
                    </p>
                  )}
                </>
              )}
            </SkeletonReveal>
          )}
        </SkeletonReveal>
      )}
    </PaneFrame>
  );
}
