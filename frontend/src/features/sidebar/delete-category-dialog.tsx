import { Button } from "../../ui/button.tsx";
import { Dialog } from "../../ui/dialog.tsx";
import { HOME_TITLES, type HomeSectionKind } from "./sections.ts";

interface DeleteCategoryDialogProps<C extends { readonly name: string }> {
  readonly category: C | null;
  /** A shared workspace category, deleted for everyone (administrators only). */
  readonly shared?: boolean;
  /** How many conversations are in it now. */
  readonly roomCount: number;
  /** The home sections those conversations return to (defaults to Channels when omitted). */
  readonly homeSections?: readonly HomeSectionKind[];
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
  homeSections?: readonly HomeSectionKind[],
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

  const homes = new Set<HomeSectionKind>(
    homeSections !== undefined && homeSections.length > 0 ? homeSections : ["channels"],
  );

  if (homes.size === 1) {
    const [only] = homes;

    if (only !== undefined) {
      const noun = NOUNS[only];
      const subject = roomCount === 1 ? `Its ${noun.one} goes` : `Its ${roomCount} ${noun.many} go`;

      return `${subject} back to ${HOME_TITLES[only]}; nothing is deleted but the category. Only you see your categories.`;
    }
  }

  const subject = roomCount === 1 ? "Its conversation goes" : `Its ${roomCount} conversations go`;

  return `${subject} back to their sections; nothing is deleted but the category. Only you see your categories.`;
}

/** "Delete Launch?": what happens to its conversations, Cancel focused first. */
export function DeleteCategoryDialog<C extends { readonly name: string }>({
  category,
  shared = false,
  roomCount,
  homeSections,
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
      description={consequence(shared, roomCount, homeSections)}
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
