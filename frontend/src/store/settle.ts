import type { State } from "./state.ts";

/** The two steps every store change ends with. */
export interface SettleSteps {
  /** Forgets the row touches no request in flight is older than `oldest`. */
  readonly pruneTouches: (state: State, oldest: number | undefined) => State;
  /** Squares the people's agent badges with the agents' statuses. */
  readonly reconcileAgentBadges: (state: State) => State;
}

/** What pruning last read: the touches and the oldest ticket in flight. */
interface PruneInput {
  readonly touches: State["rowTouches"];
  readonly oldest: number | undefined;
}

/** What the badge check last read: the people and the agents' statuses. */
interface BadgeInput {
  readonly users: State["users"];
  readonly statuses: State["agents"]["statuses"];
}

/**
 * Settling as the store runs it after every change: each step runs again only when what it reads
 * moved since its own last output, since running it on the same input changes nothing. Badges
 * read the people and the agents' statuses; pruning reads the touches and the oldest ticket.
 */
export function settleWith(
  steps: SettleSteps,
  oldestTicket: () => number | undefined,
): (state: State) => State {
  let pruned: PruneInput | null = null;

  let reconciled: BadgeInput | null = null;

  const prune = (state: State) => {
    const oldest = oldestTicket();

    if (pruned !== null && pruned.touches === state.rowTouches && pruned.oldest === oldest) {
      return state;
    }

    const next = steps.pruneTouches(state, oldest);

    pruned = { touches: next.rowTouches, oldest };

    return next;
  };

  const reconcile = (state: State) => {
    if (
      reconciled !== null &&
      reconciled.users === state.users &&
      reconciled.statuses === state.agents.statuses
    ) {
      return state;
    }

    const next = steps.reconcileAgentBadges(state);

    reconciled = { users: next.users, statuses: next.agents.statuses };

    return next;
  };

  return (state) => reconcile(prune(state));
}
