import type { HTMLAttributes } from "react";

interface LiveStatusProps extends Omit<HTMLAttributes<HTMLElement>, "role"> {
  readonly as?: "p" | "div" | "span" | "section";
}

export function LiveStatus({ as: Tag = "p", ...props }: LiveStatusProps) {
  // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- an <output> would reset with the enclosing form
  return <Tag {...props} role="status" />;
}
