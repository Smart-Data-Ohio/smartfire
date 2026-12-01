import { Button } from "../../ui/button.tsx";
import { Dialog } from "../../ui/dialog.tsx";
import { HOME_TITLES, type HomeSectionKind } from "./sections.ts";

/** Where one conversation in a deleted personal category goes back to. */
export interface DeleteDestination {
  /** Stable section identity (e.g. `shared-30` vs `shared-31`, or `boards`), not display name. */
  readonly key: string;
  readonly home: HomeSectionKind;
  readonly label: string;
}

const DEFAULT_DESTINATIONS: readonly DeleteDestination[] = [
  { key: "channels", home: "channels", label: HOME_TITLES.channels },
];

interface DeleteCategoryDialogProps<C extends { readonly name: string }> {
  readonly category: C | null;
  /** A shared workspace category, deleted for everyone (administrators only). */
  readonly shared?: boolean;
  /** How many conversations are in it now. */
  readonly roomCount: number;
  /** Where those conversations return to (defaults to Channels when omitted). */
  readonly destinations?: readonly DeleteDestination[];
  readonly onOpenChange: (open: boolean) => void;
  readonly onConfirm: (category: C) => void;
}

const NOUNS = {
  channels: { one: "channel", many: "channels" },
  boards: { one: "board", many: "boards" },
  voice: { one: "voice channel", many: "voice channels" },
  direct: { one: "conversation", many: "conversations" },
} as const satisfies Record<HomeSectionKind, { readonly one: string; readonly many: string }>;

/** What deleting a category does to its rooms, and who it changes for. */
function consequence(
  shared: boolean,
  roomCount: number,
  destinations?: readonly DeleteDestination[],
): string {
  if (shared) {
    const rooms = roomCount === 1 ? "Its channel goes" : `Its ${roomCount} channels go`;

    return roomCount === 0
      ? "The category is empty. It goes for everyone in the workspace."
      : `${rooms} back to Channels for everyone; nothing is deleted but the category.`;
  }

  if (roomCount === 0) {
    return "The category is empty. Only you see your categories.";
  }

  const list =
    destinations !== undefined && destinations.length > 0 ? destinations : DEFAULT_DESTINATIONS;

  const homes = new Set<HomeSectionKind>(list.map((destination) => destination.home));
  const sections = new Map(list.map((destination) => [destination.key, destination.label]));
  const [onlyHome] = homes;
  const noun = homes.size === 1 && onlyHome !== undefined ? NOUNS[onlyHome] : NOUNS.direct;
  const subject = roomCount === 1 ? `Its ${noun.one} goes` : `Its ${roomCount} ${noun.many} go`;
  const [onlyLabel] = sections.values();
  const target = sections.size === 1 && onlyLabel !== undefined ? onlyLabel : "their sections";

  return `${subject} back to ${target}; nothing is deleted but the category. Only you see your categories.`;
}

/** "Delete Launch?": what happens to its conversations, Cancel focused first. */
export function DeleteCategoryDialog<C extends { readonly name: string }>({
  category,
  shared = false,
  roomCount,
  destinations,
  onOpenChange,
  onConfirm,
}: DeleteCategoryDialogProps<C>) {
  return (
    <Dialog
      open={category !== null}
      onOpenChange={onOpenChange}
      role="alertdialog"
      size="sm"
      title={`Delete ${category?.name ?? "category"}${shared ? " for everyone" : ""}?`}
      description={consequence(shared, roomCount, destinations)}
      // The category's menu goes with it: land on Channels, where its rooms went.
      returnFocus={() =>
        document.querySelector<HTMLElement>(
          '[data-drop-section="channels"] .sidebar-section-trigger',
        )
      }
      footer={
        <>
          <Button variant="secondary" onClick={() => onOpenChange(false)} data-autofocus>
            Cancel
          </Button>
          <Button
            variant="danger"
            icon="trash"
            onClick={() => {
              if (category !== null) {
                onConfirm(category);
              }

              onOpenChange(false);
            }}
          >
            {shared ? "Delete shared category" : "Delete category"}
          </Button>
        </>
      }
    />
  );
}
