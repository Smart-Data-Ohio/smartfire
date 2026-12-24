/**
 * The modal dialogs that are open, the one on top last. A modal makes everything outside it
 * inert, popovers in the top layer included: what must stay usable over one goes inside it.
 */
let modals: readonly HTMLDialogElement[] = [];

const listeners = new Set<() => void>();

function emit(next: readonly HTMLDialogElement[]): void {
  modals = next;

  for (const listener of listeners) {
    listener();
  }
}

function forget(dialog: HTMLDialogElement): void {
  if (modals.includes(dialog)) {
    emit(modals.filter((open) => open !== dialog));
  }
}

/** The browser can close a dialog by itself. `close` comes late: it may be open again by then. */
function onClose({ currentTarget }: Event): void {
  if (currentTarget instanceof HTMLDialogElement && !currentTarget.open) {
    forget(currentTarget);
  }
}

/** Opens `dialog` as a modal, or just open where `showModal()` is missing. */
export function openModal(dialog: HTMLDialogElement): void {
  if ("showModal" in dialog && !dialog.open) {
    dialog.showModal();
    dialog.addEventListener("close", onClose);
    emit([...modals, dialog]);
  } else {
    dialog.setAttribute("open", "");
  }
}

export function closeModal(dialog: HTMLDialogElement): void {
  if ("close" in dialog && dialog.open) {
    dialog.close();
  }

  forget(dialog);
}

export function topModal(): HTMLDialogElement | null {
  return modals.at(-1) ?? null;
}

export function subscribeModals(listener: () => void): () => void {
  listeners.add(listener);

  return () => {
    listeners.delete(listener);
  };
}
