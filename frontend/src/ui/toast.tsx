import {
  type KeyboardEvent as ReactKeyboardEvent,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { createPortal } from "react-dom";
import { hidePopover, showPopover, supportsPopover } from "../lib/popover.ts";
import { readDurationMs } from "../motion/durations.ts";
import { afterExit } from "../motion/presence.ts";
import { Button } from "./button.tsx";
import { IconButton } from "./icon-button.tsx";
import { Icon } from "./icons/icon.tsx";
import { subscribeModals, topModal } from "./modal.ts";
import {
  dismissToast,
  removeToast,
  subscribeToasts,
  type ToastRecord,
  toastSnapshot,
} from "./toast-store.ts";
import "./toast.css";

const VISIBLE = 3;

const GAP = 8;

const PEEK = 10;

const TONE_ICON = { success: "check", danger: "alert" } as const;

/**
 * Where toasts appear: bottom-left, newest in front. Collapsed, older toasts peek out behind it as
 * a stack; hovering or focusing the stack fans it out, and pauses every dwell timer.
 *
 * A modal dialog makes everything outside it inert, so the region moves into the one on top while
 * a toast offers an action. Without one it stays out, and taps reach the dialog's controls
 * underneath. It moves in a `host` of its own, which React doesn't know has moved.
 */
export function Toaster() {
  const records = useSyncExternalStore(subscribeToasts, toastSnapshot, toastSnapshot);
  const modal = useSyncExternalStore(subscribeModals, topModal, topModal);
  const homeRef = useRef<HTMLDivElement | null>(null);
  const regionRef = useRef<HTMLElement | null>(null);

  const [host] = useState(() =>
    Object.assign(document.createElement("div"), { className: "toaster-host" }),
  );

  const [expanded, setExpanded] = useState(false);
  const [heights, setHeights] = useState<ReadonlyMap<number, number>>(new Map());

  const newest = records.at(-1)?.id;
  const dialog = records.some((record) => record.action !== undefined) ? modal : null;

  useLayoutEffect(() => {
    (dialog ?? homeRef.current)?.append(host);

    return () => host.remove();
  }, [dialog, host]);

  // What had the focus or the pointer on it can go without a `blur` or `pointerleave`.
  useLayoutEffect(() => {
    if (regionRef.current?.matches(":hover, :focus-within") !== true) {
      setExpanded(false);
    }
  }, [records.length, dialog]);

  // Re-show the region on each new toast and over each dialog that opens, so it sits on top, and
  // wherever it moved, which hid it.
  useLayoutEffect(() => {
    const region = regionRef.current;

    if (region === null || !supportsPopover(region) || newest === undefined) {
      return;
    }

    hidePopover(region);
    showPopover(region);
  }, [newest, modal, dialog]);

  const newestFirst = [...records].reverse();
  const live = newestFirst.filter((record) => !record.closing);

  const onHeight = (id: number, height: number) => {
    setHeights((current) => {
      if (current.get(id) === height) {
        return current;
      }

      const next = new Map(current);

      next.set(id, height);

      return next;
    });
  };

  // React takes a key pressed here to the app, past the dialog the region is in, whose own Escape
  // and Tab then wouldn't work.
  const onKeyDown = (event: ReactKeyboardEvent<HTMLElement>) => {
    if (dialog === null || !(event.key === "Escape" || event.key === "Tab")) {
      return;
    }

    if (!dialog.dispatchEvent(new KeyboardEvent("keydown", event.nativeEvent))) {
      event.preventDefault();
      event.stopPropagation();
    }
  };

  const region = (
    // oxlint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- expand the stack when its controls gain focus or the pointer enters
    <section
      ref={regionRef}
      className="toaster"
      aria-label="Notifications"
      popover="manual"
      data-expanded={expanded || undefined}
      onPointerEnter={() => setExpanded(true)}
      onPointerLeave={() => setExpanded(false)}
      onKeyDown={onKeyDown}
      onFocus={() => setExpanded(true)}
      onBlur={(event) => {
        if (!(
          event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget)
        )) {
          setExpanded(false);
        }
      }}
    >
      <ol className="toaster-list">
        {newestFirst.map((record) => {
          const index = Math.max(0, live.indexOf(record));
          const above = live.slice(0, index);

          const offset = expanded
            ? above.reduce((sum, item) => sum + (heights.get(item.id) ?? 56) + GAP, 0)
            : index * PEEK;

          return (
            <ToastItem
              key={record.id}
              record={record}
              index={index}
              offset={offset}
              expanded={expanded}
              paused={expanded}
              onHeight={onHeight}
            />
          );
        })}
      </ol>
    </section>
  );

  return (
    <>
      <div ref={homeRef} className="toaster-home" />
      {createPortal(region, host)}
    </>
  );
}

interface ToastItemProps {
  readonly record: ToastRecord;
  readonly index: number;
  readonly offset: number;
  readonly expanded: boolean;
  readonly paused: boolean;
  readonly onHeight: (id: number, height: number) => void;
}

function ToastItem({ record, index, offset, expanded, paused, onHeight }: ToastItemProps) {
  const ref = useRef<HTMLDivElement | null>(null);
  const remaining = useRef(-1);
  const { id, closing, persist = false } = record;

  useLayoutEffect(() => {
    const element = ref.current;

    if (element === null) {
      return;
    }

    onHeight(id, element.offsetHeight);

    if (!("ResizeObserver" in window)) {
      return;
    }

    const observer = new ResizeObserver(() => onHeight(id, element.offsetHeight));

    observer.observe(element);

    return () => observer.disconnect();
  }, [id, onHeight]);

  // Dwell, then leave on its own; paused while the stack is hovered or focused.
  useEffect(() => {
    if (paused || closing || persist) {
      return;
    }

    if (remaining.current < 0) {
      remaining.current = readDurationMs("--duration-toast-dwell") || 5000;
    }

    const started = performance.now();
    const timer = window.setTimeout(() => dismissToast(id), remaining.current);

    return () => {
      window.clearTimeout(timer);
      remaining.current -= performance.now() - started;
    };
  }, [paused, closing, persist, id]);

  useEffect(() => {
    const element = ref.current;

    if (!closing || element === null) {
      return;
    }

    return afterExit(element, () => removeToast(id));
  }, [closing, id]);

  const hidden = index >= VISIBLE && !closing;
  const scale = expanded || closing ? 1 : 1 - index * 0.04;

  return (
    <li
      className="toast-slot"
      data-front={index === 0 || undefined}
      data-hidden={hidden || undefined}
      style={{ translate: `0 ${-offset}px`, scale: `${scale}`, zIndex: 100 - index }}
    >
      <div
        ref={ref}
        className="toast t-toast"
        data-state={closing ? "closing" : "open"}
        data-tone={record.tone ?? "neutral"}
        role={record.tone === "danger" ? "alert" : "status"}
        inert={hidden}
      >
        <div className="toast-body">
          {record.tone === "success" || record.tone === "danger" ? (
            <span className="toast-icon" aria-hidden="true">
              <Icon name={TONE_ICON[record.tone]} />
            </span>
          ) : null}
          <div className="toast-text">
            <p className="toast-title">{record.title}</p>
            {record.description === undefined ? null : (
              <p className="toast-description">{record.description}</p>
            )}
          </div>
          {record.action === undefined ? null : (
            <Button
              size="sm"
              variant="secondary"
              onClick={() => {
                record.action?.onClick();
                dismissToast(id);
              }}
            >
              {record.action.label}
            </Button>
          )}
          <IconButton icon="x" label="Dismiss" size="sm" onClick={() => dismissToast(id)} />
        </div>
      </div>
    </li>
  );
}
