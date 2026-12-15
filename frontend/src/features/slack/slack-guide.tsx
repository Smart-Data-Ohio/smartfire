import { Link } from "@tanstack/react-router";
import type { SlackPersonal } from "../../gen/SlackPersonal.ts";
import type { SlackRunMode } from "../../gen/SlackRunMode.ts";
import type { SlackRunStatus } from "../../gen/SlackRunStatus.ts";
import { Icon } from "../../ui/icons/icon.tsx";
import "./slack-prompt.css";

export type GuideStepNumber = 1 | 2 | 3 | 4;

export interface ActiveGuideRun {
  readonly id: number;
  readonly mode: SlackRunMode;
  readonly status: SlackRunStatus;
}

export interface PersonalGuideProgress {
  readonly activeStep: GuideStepNumber | "done";
  readonly activeRun: ActiveGuideRun | null;
  readonly hasCompletedImport: boolean;
}

export interface GuideStep {
  readonly number: GuideStepNumber;
  readonly title: string;
  readonly body: string;
}

export interface GuideFact {
  readonly title: string;
  readonly body: string;
}

/** Plain-English steps for bringing personal Slack history into Smartfire. */
export const PERSONAL_IMPORT_STEPS: readonly GuideStep[] = [
  {
    number: 1,
    title: "Connect your Slack account",
    body: "Click Connect Slack, confirm it's you if asked, and click Allow in Slack for your workspace.",
  },
  {
    number: 2,
    title: "Scan your DMs",
    body: "Smartfire finds your DMs, group DMs, and notes to self with messages in the last 6 months. Nothing is copied yet.",
  },
  {
    number: 3,
    title: "Pick what to bring over",
    body: "Choose how far back to go, check the conversations you want, and match each person to their Smartfire account.",
  },
  {
    number: 4,
    title: "Finish up in the background",
    body: "Your history copies over quietly. Once it finishes, you can disconnect Slack anytime. Your messages stay.",
  },
];

/** Plain-English reassurances answering common questions before importing. */
export const PERSONAL_IMPORT_FACTS: readonly GuideFact[] = [
  {
    title: "Your privacy",
    body: "An imported DM or group DM is visible only to the people in it who are in Smartfire, and your notes to self go into your personal notes.",
  },
  {
    title: "No duplicates",
    body: "If a coworker already imported a DM you share, Smartfire recognizes it and skips the messages already there.",
  },
  {
    title: "No notification spam",
    body: "Imported history arrives quietly with its original dates and never triggers unread badges or alerts.",
  },
  {
    title: "Messages, replies, reactions & pins",
    body: "Files stay in Slack. Workspace channels come over separately through an administrator.",
  },
];

function isActiveStatus(status: SlackRunStatus): boolean {
  return status === "queued" || status === "running" || status === "undoing";
}

/** Computes where a person currently is in the personal Slack import flow. */
export function personalGuideProgress(page: SlackPersonal): PersonalGuideProgress {
  const connected = page.connection.state === "connected";
  const activeRow = page.runs.find((run) => isActiveStatus(run.status)) ?? null;

  const activeRun: ActiveGuideRun | null =
    activeRow === null
      ? null
      : { id: activeRow.id, mode: activeRow.mode, status: activeRow.status };

  const hasCompletedImport = page.runs.some(
    (run) => run.mode === "import" && run.status === "completed",
  );

  let activeStep: GuideStepNumber | "done";

  if (activeRun !== null) {
    activeStep = 4;
  } else if (hasCompletedImport) {
    activeStep = "done";
  } else if (!connected) {
    activeStep = 1;
  } else {
    activeStep = 2;
  }

  return { activeStep, activeRun, hasCompletedImport };
}

/** Whether to nudge this person with the in-app Slack import prompt. */
export function shouldOfferSlackPrompt(page: SlackPersonal): boolean {
  if (!page.teamKnown) {
    return false;
  }

  const progress = personalGuideProgress(page);

  return !progress.hasCompletedImport && progress.activeRun === null;
}

type StepState = "done" | "current" | "upcoming";

function stepState(step: GuideStepNumber, active: GuideStepNumber | "done"): StepState {
  if (active === "done" || step < active) {
    return "done";
  }

  return step === active ? "current" : "upcoming";
}

function activeRunBody(run: ActiveGuideRun): string {
  if (run.status === "undoing") {
    return "Your undo is running in the background. Wait for it to finish before starting a new import.";
  }

  return "Your conversations are copying over quietly in the background. You can leave and check back anytime.";
}

/** Ordered step-by-step walkthrough, highlighting where the person is when `progress` is given. */
export function SlackImportGuideList({
  progress,
}: {
  readonly progress?: PersonalGuideProgress | undefined;
}) {
  return (
    <ol className="slack-guide-steps" aria-label="Steps to import your Slack history">
      {PERSONAL_IMPORT_STEPS.map((step) => {
        const state =
          progress === undefined ? "upcoming" : stepState(step.number, progress.activeStep);

        const body =
          state === "current" && progress?.activeRun != null
            ? activeRunBody(progress.activeRun)
            : step.body;

        return (
          <li
            key={step.number}
            className="slack-guide-step"
            data-state={state}
            aria-current={state === "current" ? "step" : undefined}
          >
            <span className="slack-guide-badge" aria-hidden="true">
              {state === "done" ? <Icon name="check" size={14} /> : step.number}
            </span>
            <div className="slack-guide-copy">
              <p className="slack-guide-title">{step.title}</p>
              <p className="slack-guide-body text-muted">{body}</p>
            </div>
          </li>
        );
      })}
    </ol>
  );
}

/** The fact for people whose Slack email isn't their Smartfire one, which links to their profile. */
export const LINKED_EMAIL_FACT_TITLE = "A different email in Slack";

/**
 * Concise plain-English answers to what gets imported and how privacy works. Imports match Slack
 * people to accounts by email, including the addresses linked on the profile, so the first fact
 * says where to link a Slack email that differs from yours here.
 */
export function SlackImportFacts() {
  return (
    <ul className="slack-guide-facts">
      <li className="slack-guide-fact">
        <strong>{LINKED_EMAIL_FACT_TITLE}:</strong>{" "}
        <span className="text-muted">
          If your Slack account uses another email address, add it under Email addresses in{" "}
          <Link to="/settings">Profile settings</Link>. Confirming it matches your Slack history to
          your account and moves over any unclaimed placeholder from an earlier import. Connecting
          Slack also moves your unclaimed placeholder over.
        </span>
      </li>
      {PERSONAL_IMPORT_FACTS.map((fact) => (
        <li key={fact.title} className="slack-guide-fact">
          <strong>{fact.title}:</strong> <span className="text-muted">{fact.body}</span>
        </li>
      ))}
    </ul>
  );
}
