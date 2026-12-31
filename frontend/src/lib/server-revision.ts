/**
 * The build the server names on its API responses (`X-Rev`) and in boot. The API and sync layers
 * report what they read; whoever watches for a deploy listens. Neither imports the other.
 */

type RevisionListener = (revision: string) => void;

const listeners = new Set<RevisionListener>();

/** Reports the build a response named. A response that names none reports nothing. */
export function noteServerRevision(revision: string | null | undefined): void {
  if (revision == null || revision === "") {
    return;
  }

  for (const listener of Array.from(listeners)) {
    try {
      listener(revision);
    } catch {
      // A listener's failure is its own: the request that carried the revision goes on.
    }
  }
}

/** Calls `listener` with each reported build, repeats included. Returns how to stop. */
export function onServerRevision(listener: RevisionListener): () => void {
  listeners.add(listener);

  return () => {
    listeners.delete(listener);
  };
}
