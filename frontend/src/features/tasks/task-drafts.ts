import { useStore as useZustand } from "zustand";
import { createStore } from "zustand/vanilla";
import type { TaskItem } from "../../gen/TaskItem.ts";

export interface TaskDraft {
  readonly version: number;
  readonly optionIds: readonly string[];
  readonly body: string;
}

/**
 * Answers not sent yet, by item. They outlive their cards, which unmount as they scroll away and
 * when a quoted message is opened.
 */
const drafts = createStore<Readonly<Record<number, TaskDraft>>>()(() => ({}));

export function useTaskDraft(item: TaskItem): TaskDraft {
  const draft = useZustand(drafts, (state) => state[item.id]);

  // An edit can reuse an option id for a different choice.
  return draft?.version === item.version
    ? draft
    : { version: item.version, optionIds: [], body: draft?.body ?? "" };
}

/** Replaces an item's draft; `null` forgets it. */
export function setTaskDraft(taskId: number, draft: TaskDraft | null): void {
  drafts.setState(
    ({ [taskId]: _held, ...rest }) => (draft === null ? rest : { ...rest, [taskId]: draft }),
    true,
  );
}

/** The draft's choices the item still offers. */
export function chosenOptions(item: TaskItem, draft: TaskDraft): readonly string[] {
  const chosen = item.options
    .map((option) => option.id)
    .filter((id) => draft.optionIds.includes(id));

  return item.multiple || chosen.length < 2 ? chosen : [];
}
