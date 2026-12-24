import { useEffect, useState } from "react";
import type { ForwardDestination } from "../../gen/ForwardDestination.ts";
import type { ActionError } from "../../sync/run.ts";
import { actions } from "../../sync/runtime.ts";
import { toast } from "../../ui/toast-store.ts";
import { filterDestinations, withMoreThreads } from "./forward-targets.ts";

/** How long typing has to pause before the picker asks the server. */
const SEARCH_DELAY_MS = 150;

/** By the query asked for (`""`: every conversation): what the server answered. */
type Answers = Readonly<Record<string, readonly ForwardDestination[]>>;

export interface ForwardDestinations {
  readonly shown: readonly ForwardDestination[];
  /** The conversations are on their way, or the server is still looking past `shown`. */
  readonly loading: boolean;
  /** Why the last load or search failed. */
  readonly error: string | null;
  readonly retry: () => void;
  /** Loads a room's next threads; `null` while `shown` is only what was here already. */
  readonly loadThreads: ((destination: ForwardDestination) => void) | null;
  /** The rooms whose next threads are on their way. */
  readonly loadingThreads: ReadonlySet<number>;
}

/**
 * The places a message can go to, narrowed to `query`. The first answer has each room's latest
 * threads. When that's all of them, a search only filters it; otherwise the server searches the
 * rest too, a short pause after the last keystroke, and what's here already shows meanwhile.
 */
export function useForwardDestinations(query: string): ForwardDestinations {
  const [answers, setAnswers] = useState<Answers>({});
  const [problem, setProblem] = useState<{ query: string; message: string } | null>(null);
  const [tries, setTries] = useState(0);
  const [loadingThreads, setLoadingThreads] = useState<ReadonlySet<number>>(new Set());
  const needle = query.trim().toLowerCase();
  const every = answers[""];
  const whole = every?.every((destination) => destination.nextCursor === null) === true;
  const asked = every === undefined || whole ? "" : needle;
  const answer = answers[asked];
  const pending = answer === undefined;

  useEffect(() => {
    if (!pending) {
      return;
    }

    const timer = window.setTimeout(
      () => {
        actions.messages.forwardDestinations(asked === "" ? {} : { query: asked }).then(
          (list) => {
            setAnswers((held) => ({ ...held, [asked]: list.destinations }));
            setProblem(null);
          },
          (error: ActionError) => setProblem({ query: asked, message: error.message }),
        );
      },
      asked === "" ? 0 : SEARCH_DELAY_MS,
    );

    return () => window.clearTimeout(timer);
  }, [asked, pending, tries]);

  const loadThreads = ({ roomId, nextCursor }: ForwardDestination) => {
    if (nextCursor === null || loadingThreads.has(roomId)) {
      return;
    }

    const settled = () =>
      setLoadingThreads((held) => new Set([...held].filter((id) => id !== roomId)));

    setLoadingThreads((held) => new Set([...held, roomId]));
    actions.messages.forwardDestinations({ query: asked, roomId, before: nextCursor }).then(
      (list) => {
        settled();
        setAnswers((held) => ({
          ...held,
          [asked]: withMoreThreads(held[asked] ?? [], roomId, nextCursor, list.destinations),
        }));
      },
      (error: ActionError) => {
        settled();
        toast({
          title: "Couldn't load more threads",
          description: error.message,
          tone: "danger",
        });
      },
    );
  };

  const error = problem !== null && problem.query === asked ? problem.message : null;

  return {
    shown: answer !== undefined && asked !== "" ? answer : filterDestinations(every ?? [], needle),
    loading: pending && error === null,
    error,
    retry: () => {
      setProblem(null);
      setTries((count) => count + 1);
    },
    loadThreads: pending ? null : loadThreads,
    loadingThreads,
  };
}
