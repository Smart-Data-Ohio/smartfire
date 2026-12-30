import { useId, useLayoutEffect, useRef, useState } from "react";
import type { StoragePreview } from "../../gen/StoragePreview.ts";
import { enhanceCodeBlocks } from "../../lib/code-highlight/code-blocks.ts";
import { Button } from "../../ui/button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { Tabs, tabId } from "../../ui/tabs.tsx";
import { BodyHtml } from "../messages/body-html.tsx";

type PreviewOf<Kind extends StoragePreview["kind"]> = Extract<
  StoragePreview,
  { readonly kind: Kind }
>;

function Truncated() {
  return <p className="storage-truncated">Preview truncated</p>;
}

/** Source with a Copy button and colours, as a message's code blocks have. */
function CodePreview({ text, language }: { readonly text: string; readonly language: string }) {
  const ref = useRef<HTMLDivElement>(null);

  // The colouring moves and rewrites the block, so it is built here rather than by React.
  useLayoutEffect(() => {
    const root = ref.current;

    if (root === null) {
      return;
    }

    const pre = document.createElement("pre");
    const code = document.createElement("code");

    code.className = `language-${language}`;
    code.textContent = text;
    pre.append(code);
    root.replaceChildren(pre);

    return enhanceCodeBlocks(root);
  }, [text, language]);

  return <div ref={ref} className="message-body storage-code" />;
}

const HTML_VIEWS = [
  { value: "preview", label: "Preview" },
  { value: "source", label: "Source" },
] as const;

const HTML_PREVIEW_CSP =
  "default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; base-uri 'none'; form-action 'none'";

/** Prepends a strict CSP meta so `srcdoc` cannot load remote images, fonts, styles, or frames. */
function sandboxedHtml(source: string): string {
  return `<!doctype html><meta http-equiv="Content-Security-Policy" content="${HTML_PREVIEW_CSP}">${source}`;
}

/**
 * An agent's HTML, which nothing vouches for: it only ever renders in a frame with an empty
 * `sandbox` and a prepended `default-src 'none'` CSP, so it runs no scripts, submits no forms,
 * loads no remote resources, and has no access to the app.
 */
function HtmlPreview({ source, name }: { readonly source: string; readonly name: string }) {
  const [view, setView] = useState("preview");
  const id = useId();

  return (
    <div className="storage-html">
      <Tabs
        id={id}
        panelId={`${id}-panel`}
        label="View"
        items={HTML_VIEWS}
        value={view}
        onValueChange={setView}
      />
      <div
        id={`${id}-panel`}
        className="storage-html-panel"
        role="tabpanel"
        aria-labelledby={tabId(id, view)}
      >
        {view === "source" ? (
          <CodePreview text={source} language="html" />
        ) : (
          <iframe
            className="storage-html-frame"
            sandbox=""
            srcDoc={sandboxedHtml(source)}
            title={name}
            referrerPolicy="no-referrer"
          />
        )}
      </div>
    </div>
  );
}

/** Pairs each value with its place: rows and cells have no identity of their own. */
const numbered = <T,>(values: readonly T[]) => values.map((value, index) => ({ value, index }));

function TablePreview({ headers, rows, totalRows }: PreviewOf<"table">) {
  const width = Math.max(headers.length, ...rows.map((row) => row.length));
  const columns = Array.from({ length: width }, (_, index) => index);

  return (
    <>
      <p className="storage-table-count tabular">
        {rows.length < totalRows ? `${rows.length.toLocaleString()} of ` : null}
        {totalRows.toLocaleString()} {totalRows === 1 ? "row" : "rows"}
      </p>
      {/* oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- a wide table scrolls with the arrow keys */}
      <div className="storage-table" role="region" aria-label="Table" tabIndex={0}>
        <table>
          <thead>
            <tr>
              {columns.map((column) => (
                <th key={column} scope="col">
                  {headers[column] ?? ""}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {numbered(rows).map(({ value: row, index }) => (
              <tr key={index}>
                {columns.map((column) => (
                  <td key={column}>{row[column] ?? ""}</td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </>
  );
}

/** A stored file as its kind shows best. */
export function StoragePreviewBody({
  preview,
  name,
  onDownload,
}: {
  readonly preview: StoragePreview;
  readonly name: string;
  readonly onDownload: () => void;
}) {
  switch (preview.kind) {
    case "image":
      return <img className="storage-preview-image" src={preview.src} alt={name} />;
    case "markdown":
      return (
        <>
          <BodyHtml html={preview.bodyHtml} className="message-body storage-markdown" />
          {preview.truncated ? <Truncated /> : null}
        </>
      );
    case "html":
      return (
        <>
          <HtmlPreview source={preview.source} name={name} />
          {preview.truncated ? <Truncated /> : null}
        </>
      );
    case "table":
      return (
        <>
          <TablePreview {...preview} />
          {preview.truncated ? <Truncated /> : null}
        </>
      );
    case "code":
      return (
        <>
          <CodePreview text={preview.text} language={preview.language} />
          {preview.truncated ? <Truncated /> : null}
        </>
      );
    case "binary":
      return (
        <div className="storage-binary">
          <Icon name="file" size={28} />
          <p className="storage-binary-name">{name}</p>
          <Button variant="secondary" size="sm" icon="download" onClick={onDownload}>
            Download
          </Button>
        </div>
      );
  }
}
