import { useEffect, useEffectEvent, useRef } from "react";
import { Button, Spinner } from "../../ui/button.tsx";
import "./destinations.css";

interface NextPageProps {
  readonly state: "idle" | "loading" | "failed";
  /** What the list holds, in the plural: "threads". */
  readonly what: string;
  /** The list's scroller, as a selector for one of its parents. */
  readonly root: string;
  readonly onLoad: () => void;
}

/**
 * The end of a list that has more pages: loads the next one as it nears the view, with a spinner,
 * or Try again when that failed. Key it by the page's cursor, so a page that leaves it in view
 * loads the one after.
 */
export function NextPage({ state, what, root, onLoad }: NextPageProps) {
  const ref = useRef<HTMLDivElement | null>(null);
  const reached = useEffectEvent(onLoad);

  useEffect(() => {
    const node = ref.current;

    if (node === null || state !== "idle" || !("IntersectionObserver" in window)) {
      return;
    }

    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          reached();
        }
      },
      { root: node.closest(root), rootMargin: "0px 0px 240px 0px" },
    );

    observer.observe(node);

    return () => observer.disconnect();
  }, [state, root]);

  return (
    <div ref={ref} className="page-more">
      {state === "loading" ? <Spinner label={`Loading more ${what}`} /> : null}
      {state === "failed" ? (
        <span className="page-more-error" role="alert">
          Couldn't load more {what}.
          <Button variant="ghost" size="sm" icon="rotate-ccw" onClick={onLoad}>
            Try again
          </Button>
        </span>
      ) : null}
    </div>
  );
}
