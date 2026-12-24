import { useState } from "react";
import type { OutgoingText as Outgoing } from "../../gen/OutgoingText.ts";
import { concealedNotes, textParts } from "../../lib/concealed-text.ts";
import { Button } from "../../ui/button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";

/** Longer text starts cut to this, with a button for the rest. */
const PREVIEW_CHARACTERS = 600;

const PREVIEW_LINES = 12;

function previewOf(text: string): string {
  const head = text.split("\n").slice(0, PREVIEW_LINES).join("\n");

  return Array.from(head).slice(0, PREVIEW_CHARACTERS).join("");
}

/** Text as it is, with invisible characters and hidden comments marked. */
export function RevealedText({ text }: { readonly text: string }) {
  return textParts(text).map((part, index) =>
    part.kind === "plain" ? (
      part.text
    ) : (
      // oxlint-disable-next-line react/no-array-index-key -- parts of one fixed text
      <mark key={index} className="outgoing-mark" data-kind={part.kind}>
        {part.text}
      </mark>
    ),
  );
}

/** One text the request posts: its source in full, never rendered, with warnings above it. */
export function OutgoingText({ outgoing }: { readonly outgoing: Outgoing }) {
  const { label, text } = outgoing;
  const notes = concealedNotes(text);
  // A warning says what is marked below, so the mark has to be on the page.
  const [expanded, setExpanded] = useState(notes.length > 0);
  const preview = previewOf(text);
  const cut = !expanded && preview !== text;
  const length = Array.from(text).length;

  return (
    <section className="outgoing" aria-label={label}>
      <h4 className="outgoing-label">{label}</h4>
      {notes.map((note) => (
        <p key={note} className="outgoing-note">
          <Icon name="alert" size={14} />
          {note}
        </p>
      ))}
      <pre className="outgoing-text">
        <RevealedText text={cut ? preview : text} />
        {cut ? "…" : null}
      </pre>
      {cut ? (
        <Button variant="ghost" size="sm" onClick={() => setExpanded(true)}>
          {`Show all ${length.toLocaleString("en")} characters`}
        </Button>
      ) : null}
    </section>
  );
}
