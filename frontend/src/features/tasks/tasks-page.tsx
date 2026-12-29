import { useNavigate, useSearch } from "@tanstack/react-router";
import { type ReactElement, useId } from "react";
import type { ActOnTask } from "../../gen/ActOnTask.ts";
import type { AgentApproval } from "../../gen/AgentApproval.ts";
import type { ApprovalDecision } from "../../gen/ApprovalDecision.ts";
import type { TaskActionKind } from "../../gen/TaskActionKind.ts";
import type { TaskItem } from "../../gen/TaskItem.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { IconButton } from "../../ui/icon-button.tsx";
import { Menu, MenuGroup, MenuRadioItem } from "../../ui/menu.tsx";
import { Tabs, tabId } from "../../ui/tabs.tsx";
import { toast } from "../../ui/toast-store.ts";
import { ApprovalCard } from "../agents/approval-card.tsx";
import {
  beamedApprovalId,
  decisionAnnouncement,
  decisionFailure,
  shownStatus,
} from "../agents/approval-format.ts";
import { useLiveDecisionAnnouncements } from "../agents/approval-live.ts";
import { useListMotion } from "../destinations/list-motion.ts";
import { useAnnouncer } from "../destinations/live-region.tsx";
import { PageFrame } from "../destinations/page-frame.tsx";
import { PagedList } from "../destinations/paged-list.tsx";
import { PaneEmpty } from "../panes/pane-states.tsx";
import { useNow } from "../threads/use-now.ts";
import { TaskCard, type TaskReorder } from "./task-card.tsx";
import { setTaskDraft } from "./task-drafts.ts";
import { TASK_SORTS } from "./task-format.ts";
import { useMarkSeen, useTaskList } from "./task-hooks.ts";
import { taskQueryOf, type TasksSearch } from "./tasks-search.ts";
import "../agents/agents.css";
import "./tasks.css";

const TABS = [
  { value: "open", label: "Open" },
  { value: "archived", label: "Archived" },
] as const;

const DID: Record<TaskActionKind, string> = {
  answer: "Answered",
  done: "Done",
  dismiss: "Dismissed",
  restore: "Restored",
};

const COULD_NOT: Record<TaskActionKind, string> = {
  answer: "Couldn't post your answer",
  done: "Couldn't mark it done",
  dismiss: "Couldn't dismiss it",
  restore: "Couldn't restore it",
};

function failed(title: string) {
  return (error: Error) => {
    toast({ title, description: error.message, tone: "danger" });
  };
}

function SectionTitle({ title, count }: { readonly title: string; readonly count: number }) {
  return (
    <div role="listitem">
      <h2 className="page-section-title">
        {title}
        <span className="page-section-count">{count}</span>
      </h2>
    </div>
  );
}

interface TasksPageProps {
  readonly search: TasksSearch;
  readonly onSearchChange: (search: TasksSearch) => void;
}

/**
 * `/app/tasks`: what waits on the viewer. Open has the approval requests they may decide, then the
 * questions agents put to them; Archived has the ones they closed.
 */
export function TasksPage({ search, onSearchChange }: TasksPageProps) {
  const now = useNow();
  const query = taskQueryOf(search);
  const view = useTaskList(query);
  const onSeen = useMarkSeen();
  const { announce, region } = useAnnouncer();
  const ids = useId();
  const tabsId = `${ids}-tabs`;
  const panelId = `${ids}-panel`;
  const { archived, sort, direction } = query;
  const tab = archived ? "archived" : "open";
  const scope = `${tab}:${sort}:${direction}`;
  const ready = view.status === "ready";

  const pending = archived
    ? []
    : view.approvals.filter((approval) => shownStatus(approval, now) === "pending");

  const items = useListMotion(ready ? view.list.items : null, (item) => item.id, scope);
  const beamed = beamedApprovalId(pending, now);

  // Decisions made elsewhere while the list is shown are announced too.
  const live = useLiveDecisionAnnouncements("tasks", ready, view.approvals, announce);

  const decide = (approval: AgentApproval, decision: ApprovalDecision, note: string | null) => {
    live.noteLocal(approval.id);
    announce(decisionAnnouncement(decision, approval.summary));
    actions.approvals.decide(approval.id, decision, note).catch((error: Error) => {
      live.forgetLocal(approval.id);
      failed(decisionFailure(decision))(error);
    });
  };

  const act = (item: TaskItem, request: ActOnTask) =>
    actions.tasks.act(item.id, request).then(() => {
      if (request.action !== "restore") {
        setTaskDraft(item.id, null);
      }

      announce(`${DID[request.action]}: ${item.title}`);
    }, failed(COULD_NOT[request.action]));

  const reorderOf = (item: TaskItem): TaskReorder | null => {
    const at = view.list.items.findIndex((each) => each.id === item.id);

    // A row on its way out is no longer in the order.
    if (archived || sort !== "manual" || at === -1) {
      return null;
    }

    const above = view.list.items[at - 1];
    const below = view.list.items[at + 1];

    return {
      up: above !== undefined,
      down: below !== undefined,
      onMove: (step) => {
        const other = step === "up" ? above : below;

        if (other !== undefined) {
          actions.tasks
            .move(query, item.id, step === "up" ? "before" : "after", other.id)
            .catch(failed("Couldn't move it"));
        }
      },
    };
  };

  const rows: ReactElement[] = items.map((row) => (
    <TaskCard
      key={row.key}
      item={row.value}
      now={now}
      motion={row.motion}
      reorder={reorderOf(row.value)}
      onSeen={onSeen}
      onAct={act}
    />
  ));

  if (pending.length > 0) {
    rows.unshift(
      <SectionTitle key="approvals" title="Approvals" count={pending.length} />,
      ...pending.map((approval) => (
        <ApprovalCard
          key={`approval-${approval.id}`}
          approval={approval}
          now={now}
          motion={undefined}
          named
          beamed={approval.id === beamed}
          onDecide={decide}
        />
      )),
      ...(items.length === 0
        ? []
        : [<SectionTitle key="questions" title="Questions" count={view.list.items.length} />]),
    );
  }

  const sortLabel = TASK_SORTS.find((each) => each.value === sort)?.label ?? "Manual";

  return (
    <PageFrame
      title="Tasks"
      icon="list-checks"
      back
      tools={
        <>
          <Menu
            label="Sort"
            placement="bottom-end"
            trigger={(props) => (
              <Button
                {...props}
                variant="ghost"
                size="sm"
                trailingIcon="chevron-down"
                aria-label={`Sort: ${sortLabel}`}
              >
                {sortLabel}
              </Button>
            )}
          >
            <MenuGroup label="Sort">
              {TASK_SORTS.map((each) => (
                <MenuRadioItem
                  key={each.value}
                  checked={each.value === sort}
                  onSelect={() => onSearchChange({ tab: search.tab, sort: each.value })}
                >
                  {each.label}
                </MenuRadioItem>
              ))}
            </MenuGroup>
          </Menu>
          {sort === "manual" ? null : (
            <IconButton
              icon={direction === "asc" ? "arrow-up" : "arrow-down"}
              label={direction === "asc" ? "Ascending" : "Descending"}
              size="sm"
              onClick={() =>
                onSearchChange({ ...search, direction: direction === "asc" ? "desc" : "asc" })
              }
            />
          )}
        </>
      }
      toolbar={
        <Tabs
          id={tabsId}
          panelId={panelId}
          label="Show"
          items={TABS}
          value={tab}
          onValueChange={(value) =>
            onSearchChange({ tab: value === "archived" ? "archived" : undefined })
          }
        />
      }
    >
      <div role="tabpanel" id={panelId} aria-labelledby={tabId(tabsId, tab)} className="page-panel">
        <PagedList
          state={view}
          label="Tasks"
          errorText="Your tasks couldn't be loaded."
          isEmpty={rows.length === 0}
          empty={<PaneEmpty icon="list-checks" title={archived ? "Nothing here" : "All clear"} />}
        >
          {rows}
        </PagedList>
      </div>
      {region}
    </PageFrame>
  );
}

/** `/app/tasks`: the page, its tab and order kept in the URL. */
export function TasksRoute() {
  const search = useSearch({ from: "/shell/tasks" });
  const navigate = useNavigate();

  return (
    <TasksPage
      search={search}
      onSearchChange={(next) => void navigate({ to: "/tasks", search: next, replace: true })}
    />
  );
}
