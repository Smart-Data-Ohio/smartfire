import type { MouseEvent } from "react";

/**
 * Whether a click on a link is ours to handle. One meant for a new tab or window, or a download
 * menu, is left to the browser.
 */
export function isPlainClick(event: MouseEvent): boolean {
  return (
    !event.defaultPrevented &&
    event.button === 0 &&
    !event.metaKey &&
    !event.ctrlKey &&
    !event.shiftKey &&
    !event.altKey
  );
}
