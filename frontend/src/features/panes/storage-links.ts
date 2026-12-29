import { isPlainClick } from "../../lib/plain-click.ts";
import { parseStorageUrl, type StorageTarget } from "../../lib/storage-url.ts";
import { inCoveredSpoiler, SPOILER_REVEALED } from "../messages/spoilers.ts";
import { openStorage } from "./pane-store.ts";

/** An image from an agent's storage, as the server writes it (crates/richtext). */
const IMAGE = "img.storage-image";

interface StorageHit {
  readonly element: Element;
  readonly href: string;
  readonly target: StorageTarget;
}

/** The link to a stored file `node` is in, else the stored image it is. */
function hitAt(node: EventTarget | null): StorageHit | null {
  if (!(node instanceof Element) || inCoveredSpoiler(node)) {
    return null;
  }

  const element = node.closest("a") ?? node.closest(IMAGE);
  const href = element?.getAttribute(element.matches("a") ? "href" : "src") ?? null;
  const target = href === null ? null : parseStorageUrl(href);

  return element === null || href === null || target === null ? null : { element, href, target };
}

/** Makes each image a button, but for one in a link (its own stop) or under a spoiler. */
function syncImages(root: HTMLElement): void {
  for (const image of root.querySelectorAll<HTMLElement>(IMAGE)) {
    if (image.closest("a") === null && !inCoveredSpoiler(image)) {
      image.tabIndex = 0;
      image.setAttribute("role", "button");
    }
  }
}

/**
 * Opens the stored files a body of message HTML shows and links to in the storage pane: on a
 * click, a tap, or a key. A click meant for a new tab gets one. Returns the cleanup.
 */
export function bindStorageLinks(root: HTMLElement): () => void {
  syncImages(root);

  const open = (hit: StorageHit, event: Event) => {
    event.preventDefault();
    event.stopPropagation();
    openStorage({ kind: hit.target.path === "" ? "folder" : "file", ...hit.target });
  };

  const onClick = (event: MouseEvent) => {
    const hit = event.defaultPrevented ? null : hitAt(event.target);

    if (hit === null) {
      return;
    }

    if (isPlainClick(event)) {
      open(hit, event);
    } else if (hit.element.matches(IMAGE)) {
      // The browser does this for a link.
      event.stopPropagation();
      window.open(hit.href, "_blank", "noopener");
    }
  };

  const onAuxClick = (event: MouseEvent) => {
    const hit = event.button === 1 ? hitAt(event.target) : null;

    if (hit?.element.matches(IMAGE)) {
      window.open(hit.href, "_blank", "noopener");
    }
  };

  // Enter on a link clicks it.
  const onKeyDown = (event: KeyboardEvent) => {
    if ((event.key !== "Enter" && event.key !== " ") || event.defaultPrevented) {
      return;
    }

    const hit = hitAt(event.target);

    if (hit !== null && hit.element === event.target && hit.element.matches(IMAGE)) {
      open(hit, event);
    }
  };

  const onSpoilerRevealed = () => syncImages(root);

  root.addEventListener("click", onClick);
  root.addEventListener("auxclick", onAuxClick);
  root.addEventListener("keydown", onKeyDown);
  root.addEventListener(SPOILER_REVEALED, onSpoilerRevealed);

  return () => {
    root.removeEventListener("click", onClick);
    root.removeEventListener("auxclick", onAuxClick);
    root.removeEventListener("keydown", onKeyDown);
    root.removeEventListener(SPOILER_REVEALED, onSpoilerRevealed);
  };
}
