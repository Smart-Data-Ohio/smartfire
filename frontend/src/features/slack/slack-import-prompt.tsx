import { useMatchRoute } from "@tanstack/react-router";
import { type ComponentProps, Suspense, useEffect, useState } from "react";
import type { SlackPersonal } from "../../gen/SlackPersonal.ts";
import { lazyForUpdate as lazy } from "../../service-worker/lazy.ts";
import { useStore } from "../../store/store.ts";
import { slack } from "../../sync/admin.ts";
import { Button } from "../../ui/button.tsx";
import { Dialog } from "../../ui/dialog.tsx";
import { IconButton } from "../../ui/icon-button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { useOpenedOnce } from "../../ui/opened-once.ts";
import type { PersonalSlackImportModal } from "./personal-slack-import-modal.tsx";
import {
  personalGuideProgress,
  SlackImportFacts,
  SlackImportGuideList,
  shouldOfferSlackPrompt,
} from "./slack-guide.tsx";
import "./slack-prompt.css";

const LoadedModal = lazy(async () => {
  const module = await import("./personal-slack-import-modal.tsx");

  return { default: module.PersonalSlackImportModal };
});

/** The DM import modal, loaded the first time it opens (the shell doesn't carry it). */
function LazyImportModal(props: ComponentProps<typeof PersonalSlackImportModal>) {
  const opened = useOpenedOnce(props.open);

  return opened ? (
    <Suspense fallback={null}>
      <LoadedModal {...props} />
    </Suspense>
  ) : null;
}

const DISMISSED_PREFIX = "smartfire.slack-import-prompt.dismissed.";

function dismissedKey(userId: number): string {
  return `${DISMISSED_PREFIX}${userId}`;
}

/** Whether this user has already dismissed the in-app Slack import prompt on this browser. */
export function isSlackPromptDismissed(userId: number): boolean {
  try {
    return localStorage.getItem(dismissedKey(userId)) === "1";
  } catch {
    return false;
  }
}

/** Remembers that this user dismissed the in-app Slack import prompt. */
export function dismissSlackPrompt(userId: number): void {
  try {
    localStorage.setItem(dismissedKey(userId), "1");
  } catch {
    // Unavailable storage only means the dismissal lasts for this session.
  }
}

/**
 * A gentle, dismissible bar shown when workspace Slack import is ready and the person hasn't
 * imported their own Slack history yet. Offers a plain-English "How it works" walkthrough dialog
 * and opens the DM import modal in place. The modal stays open while its import runs, after the
 * bar itself has gone.
 */
export function SlackImportPrompt() {
  const matchRoute = useMatchRoute();
  const viewerId = useStore((state) => state.me?.user.id ?? state.boot?.user.id ?? null);
  const onSettings = matchRoute({ to: "/settings", fuzzy: true }) !== false;
  const onAdmin = matchRoute({ to: "/admin", fuzzy: true }) !== false;
  const hiddenByRoute = onSettings || onAdmin;

  const [dismissedFor, setDismissedFor] = useState<number | null>(null);

  const [personal, setPersonal] = useState<{
    readonly userId: number;
    readonly page: SlackPersonal;
  } | null>(null);

  const [guideOpen, setGuideOpen] = useState(false);
  const [modalOpen, setModalOpen] = useState(false);

  const [wasHidden, setWasHidden] = useState(hiddenByRoute);

  if (wasHidden !== hiddenByRoute) {
    setWasHidden(hiddenByRoute);

    if (hiddenByRoute) {
      setPersonal(null);
      setGuideOpen(false);
      setModalOpen(false);
    }
  }

  const dismissed =
    viewerId === null || dismissedFor === viewerId || isSlackPromptDismissed(viewerId);

  useEffect(() => {
    if (viewerId === null || dismissed || hiddenByRoute) {
      return;
    }

    let cancelled = false;

    void slack.personal().then(
      (page) => {
        if (!cancelled) {
          setPersonal({ userId: viewerId, page });
        }
      },
      () => {
        // Offline or unavailable: stay quiet so the shell never shows an error for a nudge.
      },
    );

    return () => {
      cancelled = true;
    };
  }, [viewerId, dismissed, hiddenByRoute]);

  const page = personal !== null && personal.userId === viewerId ? personal.page : null;

  const modal = (
    <LazyImportModal
      open={modalOpen}
      onOpenChange={setModalOpen}
      onChanged={() => {
        if (viewerId === null) return;

        slack.personal().then(
          (fresh) => setPersonal({ userId: viewerId, page: fresh }),
          () => undefined,
        );
      }}
    />
  );

  const offered =
    viewerId !== null &&
    !dismissed &&
    !hiddenByRoute &&
    page !== null &&
    shouldOfferSlackPrompt(page);

  const openImport = () => {
    setGuideOpen(false);
    setModalOpen(true);
  };

  const dismiss = () => {
    if (viewerId === null) return;

    dismissSlackPrompt(viewerId);
    setDismissedFor(viewerId);
    setGuideOpen(false);
  };

  // The modal keeps its place in the tree whether or not the bar shows: starting an import hides
  // the bar, and a remount would reset the modal to its first step.
  return (
    <>
      {offered ? (
        <>
          <section className="slack-prompt" aria-label="Import your Slack history">
            <div className="slack-prompt-inner">
              <Icon name="download" size={16} className="slack-prompt-icon" />
              <p className="slack-prompt-copy">
                <strong>Moving from Slack?</strong> Bring your DMs, group DMs, and notes to self
                into Smartfire.
              </p>
              <div className="slack-prompt-actions">
                <Button size="sm" variant="ghost" onClick={() => setGuideOpen(true)}>
                  How it works
                </Button>
                <Button size="sm" variant="primary" onClick={openImport}>
                  Import from Slack
                </Button>
                <IconButton
                  icon="x"
                  size="sm"
                  label="Dismiss Slack import prompt"
                  onClick={dismiss}
                />
              </div>
            </div>
          </section>
          <Dialog
            open={guideOpen}
            onOpenChange={setGuideOpen}
            size="md"
            title="Import your personal Slack history"
            description="Bring your DMs, group DMs, and notes to self from Slack into Smartfire in a few clicks. No file exports needed."
            footer={
              <>
                <Button variant="secondary" onClick={() => setGuideOpen(false)}>
                  Not now
                </Button>
                <Button variant="primary" data-autofocus onClick={openImport}>
                  Import from Slack
                </Button>
              </>
            }
          >
            <div className="slack-dialog-content">
              <SlackImportGuideList progress={personalGuideProgress(page)} />
              <section className="slack-dialog-facts" aria-label="Good to know">
                <h3 className="slack-dialog-subheading">Good to know</h3>
                <SlackImportFacts />
              </section>
            </div>
          </Dialog>
        </>
      ) : null}
      {modal}
    </>
  );
}
