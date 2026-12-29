/**
 * Shared versioned Channel Doc side pane: rendered view, Markdown editor with live update and
 * optimistic-lock conflict handling, and append-only version history with restore.
 */

import {
  type KeyboardEvent as ReactKeyboardEvent,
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
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { IconButton } from "../../ui/icon-button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { SkeletonReveal } from "../../ui/skeleton.tsx";
import { Tooltip } from "../../ui/tooltip.tsx";
import { BodyHtml } from "../messages/body-html.tsx";
import { timeAgo } from "../threads/thread-format.ts";
import { useNow } from "../threads/use-now.ts";
import { PaneFrame, RoomName } from "./pane-frame.tsx";
import { PaneEmpty, PaneError, PaneListSkeleton } from "./pane-states.tsx";
import "./doc-pane.css";

const BUDGET_WARN_RATIO = 0.8;

const HISTORY_PAGE_LIMIT = 50;

const utf8Encoder = new TextEncoder();

type LoadState =
  | { readonly status: "loading" }
  | { readonly status: "error"; readonly message: string }
  | { readonly status: "ready"; readonly doc: RoomDoc };

type PaneMode =
  | { readonly kind: "view" }
  | {
      readonly kind: "edit";
      readonly draft: string;
      readonly baseVersion: number;
      readonly saving: boolean;
      readonly error: string | null;
      readonly conflict: RoomDoc | null;
      readonly showConflictPreview: boolean;
      readonly liveUpdate: RoomDocUpdated | null;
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

function formatUpdateNotice(version: number, author: RoomDocAuthor | null): string {
  return author === null ? `Updated to v${version}` : `Updated to v${version} by ${author.name}`;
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
  const [load, setLoad] = useState<LoadState>({ status: "loading" });
  const [mode, setMode] = useState<PaneMode>({ kind: "view" });
  const requestIdRef = useRef(0);
  const historyRequestIdRef = useRef(0);

  const loadDoc = useCallback(
    (quiet: boolean) => {
      const reqId = requestIdRef.current + 1;

      requestIdRef.current = reqId;

      if (!quiet) {
        setLoad({ status: "loading" });
      }

      actions.roomDoc.read(roomId).then(
        (fetched) => {
          if (requestIdRef.current !== reqId) {
            return;
          }

          setLoad({ status: "ready", doc: fetched });
          setMode((current) => {
            if (current.kind !== "edit") {
              return current;
            }

            const latestKnown = Math.max(
              current.baseVersion,
              current.conflict?.version ?? 0,
              current.liveUpdate?.version ?? 0,
            );

            if (fetched.version <= latestKnown) {
              return current;
            }

            const update: RoomDocUpdated = {
              roomId: fetched.roomId,
              version: fetched.version,
              body: fetched.body,
              bodyHtml: fetched.bodyHtml,
              updatedBy: fetched.updatedBy,
              updatedAt: fetched.updatedAt,
            };

            return { ...current, liveUpdate: update };
          });
        },
        (error: Error) => {
          if (requestIdRef.current !== reqId || quiet) {
            return;
          }

          setLoad({ status: "error", message: error.message });
        },
      );
    },
    [roomId],
  );

  // Initial load and reset when room changes.
  useEffect(() => {
    setMode({ kind: "view" });
    loadDoc(false);
  }, [loadDoc]);

  // Live sync subscription: View updates immediately; Edit never clobbers the textarea.
  useEffect(() => {
    return actions.roomDoc.watch(
      roomId,
      (update) => {
        setLoad((current) =>
          current.status === "ready"
            ? { status: "ready", doc: applyRoomDocUpdate(current.doc, update) }
            : current,
        );
        setMode((current) => {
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

          return { ...current, liveUpdate: update };
        });
      },
      () => {
        loadDoc(true);
      },
    );
  }, [roomId, loadDoc]);

  const enterEdit = (draft: string, baseVersion: number) => {
    setMode({
      kind: "edit",
      draft,
      baseVersion,
      saving: false,
      error: null,
      conflict: null,
      showConflictPreview: false,
      liveUpdate: null,
    });
  };

  const openHistory = () => {
    const reqId = historyRequestIdRef.current + 1;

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

    actions.roomDoc.versions(roomId, { limit: HISTORY_PAGE_LIMIT }).then(
      (page) => {
        if (historyRequestIdRef.current !== reqId) {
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
        if (historyRequestIdRef.current !== reqId) {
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
    const beforeVersion = mode.nextBeforeVersion;

    setMode((current) =>
      current.kind === "history" ? { ...current, loadingMore: true, error: null } : current,
    );

    actions.roomDoc.versions(roomId, { beforeVersion, limit: HISTORY_PAGE_LIMIT }).then(
      (page) => {
        if (historyRequestIdRef.current !== reqId) {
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
        if (historyRequestIdRef.current !== reqId) {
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

    setMode((current) =>
      current.kind === "edit" ? { ...current, saving: true, error: null } : current,
    );

    actions.roomDoc.update(roomId, draft, targetBaseVersion).then(
      (outcome) => {
        if (outcome.kind === "saved") {
          setLoad({ status: "ready", doc: outcome.doc });
          setMode({ kind: "view" });

          return;
        }

        // HTTP 409 conflict: preserve unsaved draft and surface latest server doc.
        setLoad({ status: "ready", doc: outcome.doc });
        setMode((current) =>
          current.kind === "edit"
            ? {
                ...current,
                saving: false,
                conflict: outcome.doc,
                liveUpdate: null,
                error: null,
              }
            : current,
        );
      },
      (error: Error) => {
        setMode((current) =>
          current.kind === "edit" ? { ...current, saving: false, error: error.message } : current,
        );
      },
    );
  };

  const onEditorKeyDown = (event: ReactKeyboardEvent<HTMLTextAreaElement>) => {
    if ((event.metaKey || event.ctrlKey) && event.key === "Enter") {
      event.preventDefault();
      saveEdit();
    }
  };

  const readyDoc = load.status === "ready" ? load.doc : null;
  const editBytes = mode.kind === "edit" ? docByteLength(mode.draft) : 0;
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
      <Button variant="ghost" size="sm" onClick={() => setMode({ kind: "view" })}>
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
          <Button
            variant="ghost"
            size="sm"
            disabled={mode.saving}
            onClick={() => setMode({ kind: "view" })}
          >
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
            readyDoc.version === 0 && readyDoc.body === "" ? (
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
                {readyDoc.body === "" ? (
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
                      <Button
                        variant="secondary"
                        size="sm"
                        onClick={() => {
                          const latest = mode.liveUpdate ?? mode.conflict;

                          if (latest === null) return;

                          enterEdit(latest.body, latest.version);
                        }}
                      >
                        Load latest
                      </Button>
                    </div>
                  </div>
                  {mode.showConflictPreview ? (
                    <div className="doc-pane-conflict-preview">
                      {mode.conflict.body === "" ? (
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
              ) : mode.liveUpdate !== null ? (
                <div className="doc-pane-banner" role="status">
                  <div className="doc-pane-banner-row">
                    <span>
                      {formatUpdateNotice(mode.liveUpdate.version, mode.liveUpdate.updatedBy)}
                    </span>
                    <Button
                      variant="secondary"
                      size="sm"
                      onClick={() => {
                        const latest = mode.liveUpdate;

                        if (latest === null) return;

                        enterEdit(latest.body, latest.version);
                      }}
                    >
                      Reload
                    </Button>
                  </div>
                </div>
              ) : null}

              <div className="doc-pane-editor-wrap">
                <textarea
                  className="doc-pane-editor"
                  aria-label="Channel doc"
                  data-pane-autofocus
                  value={mode.draft}
                  disabled={mode.saving}
                  onChange={(event) => {
                    const nextDraft = event.target.value;

                    setMode((current) =>
                      current.kind === "edit"
                        ? { ...current, draft: nextDraft, error: null }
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
                              {entry.body === "" ? (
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
                                    onClick={() => enterEdit(entry.body, readyDoc.version)}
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
