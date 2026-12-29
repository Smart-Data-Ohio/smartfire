import { useId } from "react";
import type { PostingMode } from "../../gen/PostingMode.ts";
import { POSTING_OPTIONS } from "./room-forms.ts";

/** Who may post in the room: the create and settings dialogs' selector. */
export function PostingField({
  value,
  onChange,
}: {
  readonly value: PostingMode;
  readonly onChange: (value: PostingMode) => void;
}) {
  const id = useId();

  return (
    <div className="field">
      <label className="field-label" htmlFor={id}>
        Posting
      </label>
      <select
        id={id}
        className="input"
        value={value}
        onChange={(event) => {
          const picked = POSTING_OPTIONS.find((option) => option.value === event.target.value);

          if (picked !== undefined) onChange(picked.value);
        }}
      >
        {POSTING_OPTIONS.map((option) => (
          <option key={option.value} value={option.value}>
            {option.label}
          </option>
        ))}
      </select>
    </div>
  );
}
