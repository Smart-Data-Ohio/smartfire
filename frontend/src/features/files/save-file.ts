import type { MouseEvent } from "react";
import type { Attachment } from "../../gen/Attachment.ts";
import { gatedFetch } from "../../lib/network-gate.ts";
import { isPlainClick } from "../../lib/plain-click.ts";
import { dismissToast, toast, toastSnapshot } from "../../ui/toast-store.ts";

/** WebKit's name for an app opened from the iPhone or iPad Home Screen; TypeScript has none. */
type HomeScreenNavigator = Navigator & { readonly standalone?: boolean };

type OpenedFile = Pick<Attachment, "url" | "downloadUrl" | "filename" | "contentType">;

/**
 * What a new view shows: the files the server sends to be shown (`ALLOWED_INLINE` in
 * `crates/storage/src/content_types.rs`) that WebKit has a viewer for. The server sends any other
 * type as a download.
 */
const VIEWABLE: ReadonlySet<string> = new Set([
  "image/png",
  "image/jpeg",
  "image/gif",
  "image/webp",
  "image/avif",
  "application/pdf",
]);

/** How long a file may take to arrive before the person is told it's on its way. */
const SLOW_MS = 600;

/**
 * The files on their way to the share sheet, by address, each with what says so. Another tap waits
 * for the first, and gets told again.
 */
const underway = new Map<string, () => void>();

/**
 * Whether files leave through the share sheet. An app on the iPhone or iPad Home Screen can't
 * follow a download link: it does nothing, or shows an "Open in…" page with no way back
 * (https://bugs.webkit.org/show_bug.cgi?id=290847). A Mac's Dock app has no touch screen and
 * downloads as Safari does.
 */
function savesByShareSheet(): boolean {
  const browser: HomeScreenNavigator = navigator;

  return browser.standalone === true && browser.maxTouchPoints > 0 && "canShare" in browser;
}

/**
 * Saves the file at `url`, which the server sends as an attachment, without leaving the page. An
 * empty `filename` keeps the server's.
 */
export function saveUrl(url: string, filename: string): void {
  if (savesByShareSheet()) {
    void fetchAndShare(url, filename);
  } else {
    followDownloadLink(url, filename);
  }
}

/** Opens a file in a new tab or view. */
export function openFile(file: OpenedFile): void {
  if (opensBlank(file)) {
    saveUrl(file.downloadUrl, file.filename);
  } else {
    window.open(file.url, "_blank", "noopener");
  }
}

/**
 * The click on a link to a file, which opens in a new tab or view unless that would stay blank. A
 * click with a modifier key is left to the browser.
 */
export function followFileLink(event: MouseEvent<HTMLAnchorElement>, file: OpenedFile): void {
  if (isPlainClick(event) && opensBlank(file)) {
    event.preventDefault();
    saveUrl(file.downloadUrl, file.filename);
  }
}

/** A Home Screen app opens a white page over itself for a file that arrives as a download. */
function opensBlank(file: OpenedFile): boolean {
  return savesByShareSheet() && !VIEWABLE.has(file.contentType);
}

/** Saves a file the page made itself. */
export function saveBlob(blob: Blob, filename: string): void {
  if (savesByShareSheet()) {
    void share(new File([blob], filename, { type: blob.type }));

    return;
  }

  const url = URL.createObjectURL(blob);

  followDownloadLink(url, filename);
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** Downloads through a throwaway link, so the browser saves instead of navigating. */
function followDownloadLink(url: string, filename: string): void {
  const link = document.createElement("a");

  link.href = url;
  link.download = filename;
  link.rel = "noopener";
  link.hidden = true;
  document.body.append(link);
  link.click();
  link.remove();
}

async function fetchAndShare(url: string, filename: string): Promise<void> {
  const sayAgain = underway.get(url);

  if (sayAgain !== undefined) {
    sayAgain();

    return;
  }

  const label = filename === "" ? "the file" : filename;
  let waiting: number | null = null;

  const sayItsComing = () => {
    clearTimeout(slow);

    if (!toastSnapshot().some((record) => record.id === waiting && !record.closing)) {
      waiting = toast({ title: `Getting ${label}`, persist: true });
    }
  };

  const slow = setTimeout(sayItsComing, SLOW_MS);

  underway.set(url, sayItsComing);

  let file: File;

  try {
    file = await fetchFile(url, filename);
  } catch {
    toast({
      title: `Couldn't download ${label}`,
      description: "Check your connection and try again.",
      tone: "danger",
    });

    return;
  } finally {
    clearTimeout(slow);
    underway.delete(url);

    if (waiting !== null) {
      dismissToast(waiting);
    }
  }

  await share(file);
}

async function fetchFile(url: string, filename: string): Promise<File> {
  const response = await gatedFetch(url);
  const disposition = response.headers.get("Content-Disposition") ?? "";

  // Anything else is a page about the file: signing in, or confirming it's you.
  if (!response.ok || !disposition.startsWith("attachment")) {
    throw new Error(`No file at ${url}: ${response.status}`);
  }

  const blob = await response.blob();

  return new File([blob], filename === "" ? sentName(disposition) : filename, { type: blob.type });
}

/** The plain `filename="…"` of a `Content-Disposition` header. */
function sentName(disposition: string): string {
  return /;\s*filename="([^"]+)"/i.exec(disposition)?.[1] ?? "download";
}

/** Opens the share sheet, whose "Save to Files" or "Save Image" keeps the file. */
async function share(file: File): Promise<void> {
  // Only the file: iOS saves a title or text as a second file beside it.
  const data = { files: [file] };

  if (!navigator.canShare(data)) {
    toast({ title: `This device can't save ${file.name}`, tone: "danger" });

    return;
  }

  try {
    await navigator.share(data);
  } catch (error) {
    const reason = error instanceof DOMException ? error.name : "";

    if (reason === "AbortError") {
      return;
    }

    // The file took longer than the tap counts for, or another file's sheet is still up: another
    // tap opens the sheet.
    if (reason === "NotAllowedError" || reason === "InvalidStateError") {
      toast({
        title: `${file.name} is ready`,
        persist: true,
        action: { label: "Save", onClick: () => void share(file) },
      });

      return;
    }

    toast({ title: `Couldn't save ${file.name}`, tone: "danger" });
  }
}
