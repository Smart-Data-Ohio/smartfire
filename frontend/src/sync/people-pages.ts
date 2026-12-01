import type { DirectoryPerson } from "../gen/DirectoryPerson.ts";
import type { PeopleDirectory } from "../gen/PeopleDirectory.ts";
import type { PersonProfile } from "../gen/PersonProfile.ts";
import type { Settings } from "../gen/Settings.ts";
import type { User } from "../gen/User.ts";
import { sameUserRow } from "../store/ordering.ts";
import { landsOver } from "../store/revision.ts";
import { mutations, store } from "../store/store.ts";

/** The requests the people pages make, as promises (the runtime's in the app, fakes in tests). */
export interface PeopleRequests {
  readonly directory: () => Promise<PeopleDirectory>;
  /** `card`: the user card's read, with no sign-in link. */
  readonly profile: (userId: number, card: boolean) => Promise<PersonProfile>;
  readonly setBanned: (userId: number, banned: boolean) => Promise<PersonProfile>;
  readonly setDndAllowance: (userId: number, allowed: boolean) => Promise<Settings>;
}

/** A person's DND writes: how many are in flight, and the number of the latest to start. */
interface DndWrites {
  readonly inFlight: number;
  readonly latest: number;
}

/** Where someone's DND writes stood when a read started. */
interface DndMark {
  readonly latest: number;
  /** A write was in flight: the read may have seen the allowance from before it. */
  readonly pending: boolean;
}

/** How many times a person's page is fetched again when a later copy of them overtook it. */
export const PROFILE_REFETCHES = 3;

/** Why a person's page gave up: every reply was older than the copy of them already held. */
export const PROFILE_OUT_OF_DATE = "Couldn't load the latest profile";

/**
 * The people directory and a person's page: plain promises over the S7 people endpoints, each
 * reply's users landed in the store first. The store keeps whichever copy of a user has the later
 * `updatedAt`, so replies may land in any order; a person's page whose user a later copy overtook
 * is fetched again, which ends because the server's `updatedAt` only moves forward. Their DND
 * allowance lives in the store too, where its own writes win over reads they overlap. Banning
 * fails as `admin`'s writes do.
 */
export function peoplePagesOver(requests: PeopleRequests) {
  const dndWrites = new Map<number, DndWrites>();
  let dndWritesStarted = 0;

  /** Where someone's DND writes stand as a read starts. */
  function dndMark(userId: number): DndMark {
    const writes = dndWrites.get(userId);

    return { latest: writes?.latest ?? 0, pending: (writes?.inFlight ?? 0) > 0 };
  }

  /**
   * Lands the DND allowance a read brought, unless a DND write on them was in flight when the
   * read started, is in flight now, or started since: the write's reply is newer, and lands itself.
   */
  function landReadAllowance(userId: number, mark: DndMark, allowed: boolean | null): void {
    const writes = dndWrites.get(userId);

    if (
      allowed === null ||
      mark.pending ||
      (writes !== undefined && (writes.inFlight > 0 || writes.latest !== mark.latest))
    ) {
      return;
    }

    mutations.setDndAllowance(userId, allowed);
  }

  /**
   * Whether the store holds a later copy of this user than `user`: a later revision, or, at the
   * same revision (a repeated server clock), a different row observed later.
   */
  function overtaken(user: User): boolean {
    const held = store.getState().users[user.id];

    return !landsOver(held, user) || (held !== undefined && !sameUserRow(held, user));
  }

  /** Reconciles the store's presence from a profile read unless a newer live update landed meanwhile. */
  function landReadPresence(profile: PersonProfile, since: number): void {
    if (profile.status === null) {
      return;
    }

    mutations.setPresence(
      [
        {
          userId: profile.user.id,
          presence: profile.status.presence,
          statusText: profile.status.statusText,
        },
      ],
      since,
    );
  }

  async function readProfile(
    userId: number,
    card: boolean,
    signal: AbortSignal | undefined,
  ): Promise<PersonProfile> {
    for (let refetches = 0; ; refetches += 1) {
      const mark = dndMark(userId);
      const presenceSince = store.getState().presenceClock;
      const profile = await requests.profile(userId, card);

      mutations.mergeUsers([profile.user]);

      if (!overtaken(profile.user)) {
        landReadAllowance(userId, mark, profile.dndAllowed);
        landReadPresence(profile, presenceSince);

        return { ...profile, user: store.getState().users[userId] ?? profile.user };
      }

      if (signal?.aborted === true) throw new Error("The page was left");

      if (refetches >= PROFILE_REFETCHES) throw new Error(PROFILE_OUT_OF_DATE);
    }
  }

  const pages = {
    directory: (): Promise<readonly DirectoryPerson[]> =>
      requests.directory().then((list) => {
        mutations.mergeUsers(list.users);

        return list.people;
      }),

    /**
     * Someone's page, fetched again (up to `PROFILE_REFETCHES` times) while the store holds a later
     * copy of them, then refused with `PROFILE_OUT_OF_DATE` rather than answered mixed: a server
     * clock that stepped back can keep every reply older. `signal` stops the refetching when the
     * page goes.
     */
    profile: (userId: number, signal?: AbortSignal): Promise<PersonProfile> =>
      readProfile(userId, false, signal),

    /** What the user card shows of them: their page without the sign-in link, read the same way. */
    cardProfile: (userId: number, signal?: AbortSignal): Promise<PersonProfile> =>
      readProfile(userId, true, signal),

    /** Bans them (`true`) or removes the ban (`false`); answers their page as it now stands. */
    setBanned: async (
      userId: number,
      banned: boolean,
      signal?: AbortSignal,
    ): Promise<PersonProfile> => {
      const mark = dndMark(userId);
      const presenceSince = store.getState().presenceClock;
      const profile = await requests.setBanned(userId, banned);

      mutations.mergeUsers([profile.user]);

      if (overtaken(profile.user)) {
        return pages.profile(userId, signal);
      }

      landReadAllowance(userId, mark, profile.dndAllowed);
      landReadPresence(profile, presenceSince);

      return { ...profile, user: store.getState().users[userId] ?? profile.user };
    },

    /**
     * Lets them through your Do Not Disturb (`true`) or not. The answer lands in the store if no
     * later change to their allowance started meanwhile, wherever the page that asked has gone.
     */
    setDndAllowance: (userId: number, allowed: boolean): Promise<Settings> => {
      dndWritesStarted += 1;

      const number = dndWritesStarted;
      const before = dndWrites.get(userId);

      dndWrites.set(userId, { inFlight: (before?.inFlight ?? 0) + 1, latest: number });

      return requests
        .setDndAllowance(userId, allowed)
        .then((settings) => {
          if (dndWrites.get(userId)?.latest === number) mutations.setDndAllowance(userId, allowed);

          return settings;
        })
        .finally(() => {
          const writes = dndWrites.get(userId);

          if (writes !== undefined) {
            dndWrites.set(userId, { ...writes, inFlight: writes.inFlight - 1 });
          }
        });
    },
  };

  return pages;
}
