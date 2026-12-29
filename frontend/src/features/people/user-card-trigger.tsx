import { type MouseEvent, type PointerEvent, type ReactNode, useEffect, useRef } from "react";
import type { Placement } from "../../lib/anchor.ts";
import { useActionSheet } from "../../ui/action-sheet.tsx";
import { AgentProfileLink, useAgentIdOf } from "../agents/agent-link.tsx";
import { UNKNOWN_NAME, useUser } from "./people.ts";
import { UserAvatar } from "./user-avatar.tsx";
import {
  hoverEnter,
  hoverLeave,
  openByClick,
  releaseAnchor,
  useUserCardExpanded,
} from "./user-card-store.ts";

interface TriggerProps {
  readonly userId: number;
  /** Where the card hangs off the trigger: below a name, beside an avatar. */
  readonly placement?: Placement;
  readonly children: ReactNode;
}

interface ButtonTriggerProps extends TriggerProps {
  readonly className?: string;
  /** Its accessible name, for a trigger whose contents have none (a decorative avatar). */
  readonly label?: string;
  /**
   * A second trigger for the same person beside their name (the avatar): out of the tab order and
   * hidden from assistive tech, so the name is the one stop. A click still opens the card, and
   * never focuses it.
   */
  readonly duplicate?: boolean;
}

/** Closes the card when the element it hangs off goes away. */
function useReleaseOnUnmount(ref: { readonly current: Element | null }): void {
  useEffect(() => {
    const element = ref.current;

    return () => {
      if (element !== null) {
        releaseAnchor(element);
      }
    };
  }, [ref]);
}

/**
 * A name or avatar that opens someone's card: after a moment's hover with a mouse, or at once on a
 * click, a tap, Enter or Space (focus then moves into the card, and Esc brings it back here).
 */
export function UserCardTrigger({
  userId,
  placement = "bottom-start",
  className,
  label,
  duplicate = false,
  children,
}: ButtonTriggerProps) {
  const ref = useRef<HTMLButtonElement | null>(null);

  useReleaseOnUnmount(ref);

  const expanded = useUserCardExpanded(ref);
  const target = (anchor: HTMLElement) => ({ userId, anchor, placement });

  return (
    <button
      ref={ref}
      type="button"
      className={className === undefined ? "user-card-trigger" : `user-card-trigger ${className}`}
      aria-label={label}
      aria-haspopup="dialog"
      aria-expanded={duplicate ? undefined : expanded}
      data-user-card-trigger={userId}
      onPointerEnter={(event: PointerEvent<HTMLButtonElement>) =>
        hoverEnter(target(event.currentTarget), event.pointerType)
      }
      onPointerLeave={hoverLeave}
      onMouseDown={duplicate ? (event) => event.preventDefault() : undefined}
      onClick={(event: MouseEvent<HTMLButtonElement>) => openByClick(target(event.currentTarget))}
      tabIndex={duplicate ? -1 : undefined}
      aria-hidden={duplicate || undefined}
    >
      {children}
    </button>
  );
}

/**
 * Hover intent alone, for a trigger that already does something on click (a link to an agent's
 * profile, a row that opens a conversation): it never nests a button in a link or a button. The
 * wrapper takes no box (`display: contents`); the card hangs off its first element.
 */
export function UserCardHover({ userId, placement = "bottom-start", children }: TriggerProps) {
  const ref = useRef<HTMLSpanElement | null>(null);

  useReleaseOnUnmount(ref);

  const onPointerEnter = (event: PointerEvent<HTMLSpanElement>) => {
    const host = event.currentTarget;
    const first = host.firstElementChild;

    hoverEnter(
      { userId, anchor: first instanceof HTMLElement ? first : host, placement },
      event.pointerType,
    );
  };

  return (
    <span
      ref={ref}
      className="user-card-hover"
      onPointerEnter={onPointerEnter}
      onPointerLeave={hoverLeave}
    >
      {children}
    </span>
  );
}

/**
 * An author's name or avatar: an agent's still opens its profile on click (the card shows on
 * hover), anyone else's opens their card.
 */
export function AuthorCardTrigger({
  userId,
  placement = "bottom-start",
  className,
  label,
  duplicate = false,
  children,
}: ButtonTriggerProps) {
  const agentId = useAgentIdOf(userId);
  const named = label === undefined ? {} : { label };
  const styled = className === undefined ? {} : { className };

  if (agentId !== null) {
    return (
      <UserCardHover userId={userId} placement={placement}>
        <AgentProfileLink userId={userId} duplicate={duplicate} {...named} {...styled}>
          {children}
        </AgentProfileLink>
      </UserCardHover>
    );
  }

  return (
    <UserCardTrigger
      userId={userId}
      placement={placement}
      duplicate={duplicate}
      {...named}
      {...styled}
    >
      {children}
    </UserCardTrigger>
  );
}

/**
 * A list row's author avatar, above the row's cover. With a mouse it's a second trigger beside the
 * name. On a touch phone it's the only one (the name there is part of the row's own target), named
 * for assistive tech and grown to a thumb's size around the avatar.
 */
export function RowAuthorAvatar({
  userId,
  size = 36,
}: {
  readonly userId: number;
  readonly size?: number;
}) {
  const touchPhone = useActionSheet();
  const name = useUser(userId)?.name ?? UNKNOWN_NAME;
  const avatar = <UserAvatar userId={userId} size={size} decorative roundPeople />;

  if (touchPhone) {
    return (
      <AuthorCardTrigger
        userId={userId}
        placement="right-start"
        label={name}
        className="user-card-touch-avatar"
      >
        {avatar}
      </AuthorCardTrigger>
    );
  }

  return (
    <AuthorCardTrigger userId={userId} placement="right-start" duplicate>
      {avatar}
    </AuthorCardTrigger>
  );
}

/**
 * A list row's author name: it opens their card with a mouse or a keyboard. On a touch phone it's
 * plain text, so a thumb on it opens the row rather than landing on a sliver of a target.
 */
export function RowAuthorName({
  userId,
  children,
}: {
  readonly userId: number;
  readonly children: ReactNode;
}) {
  const touchPhone = useActionSheet();

  return touchPhone ? children : <AuthorCardTrigger userId={userId}>{children}</AuthorCardTrigger>;
}
