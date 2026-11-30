import { type KeyboardEvent, useEffect, useId, useMemo, useRef, useState } from "react";
import {
  baseTokenColours,
  endCustomTokenPreview,
  previewCustomTokens,
  useAppearance,
  useResolvedTheme,
} from "../../lib/appearance.ts";
import {
  type ColourReader,
  type ContrastResult,
  type CustomTokens,
  type CustomTokensPatch,
  contrastReport,
  customTokensPatch,
  EDITOR_TOKENS,
  formatRatio,
  normalizeHex,
  PALETTE_FIELD_GROUPS,
  type PaletteField,
  type PaletteTheme,
  presetPaints,
  resetField,
  sameThemeTokens,
  setFieldColour,
  type ThemeCustomTokens,
  themeColours,
  toHex,
} from "../../lib/custom-palette.ts";
import { PALETTES } from "../../lib/palette.ts";
import { Button } from "../../ui/button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { type TabItem, Tabs } from "../../ui/tabs.tsx";

const FULL_HEX = /^#?[\da-f]{6}$/i;

const THEME_TABS: readonly TabItem[] = [
  { value: "light", label: "Light", icon: "sun" },
  { value: "dark", label: "Dark", icon: "moon" },
];

/**
 * Settings → Appearance → Custom palette: the chosen preset's main colours, editable independently
 * for light and dark themes, shown across the app and in the preview card as they change (through
 * `previewCustomTokens`) and saved to the account as `lightTokens` / `darkTokens`. Contrast below
 * WCAG AA is called out for the theme being edited, never refused.
 */
export function PaletteEditor({
  disabled,
  onSave,
}: {
  readonly disabled: boolean;
  readonly onSave: (patch: CustomTokensPatch) => Promise<void>;
}) {
  const { palette, customTokens, hasLegacyCustomTokens } = useAppearance();
  const activeTheme = useResolvedTheme();
  const [selectedTheme, setSelectedTheme] = useState<PaletteTheme | null>(null);
  const editingTheme: PaletteTheme = selectedTheme ?? activeTheme;
  // This editor's claim on the preview, so a save finishing after it closed leaves the next alone.
  const [owner] = useState(() => Symbol("palette editor"));
  // Colours being tried out across both themes; null while the editor shows the account's own.
  const [draft, setDraft] = useState<ThemeCustomTokens | null>(null);
  const latest = useRef<ThemeCustomTokens | null>(null);
  const tokens = draft ?? customTokens;
  const themeTokens = tokens[editingTheme];

  // What each token starts from in both themes, as the page computes it (workspace CSS included).
  const bases = useMemo(() => {
    const computed = baseTokenColours(EDITOR_TOKENS);
    const read: ColourReader = (token, scheme) => computed[scheme].get(token) ?? null;

    return {
      light: presetPaints(palette, "light", read),
      dark: presetPaints(palette, "dark", read),
    };
  }, [palette]);

  const colours = useMemo(() => themeColours(tokens, bases, palette), [tokens, bases, palette]);
  const presetLabel = PALETTES.find((choice) => choice.value === palette)?.label ?? "the preset";
  const dirty = draft !== null && !sameThemeTokens(draft, customTokens);
  const themeCustomised = Object.keys(themeTokens).length > 0;

  // Leaving the page drops whatever wasn't saved.
  useEffect(() => () => endCustomTokenPreview(owner), [owner]);

  const editTheme = (nextThemeTokens: CustomTokens) => {
    const next: ThemeCustomTokens =
      editingTheme === "light"
        ? { light: nextThemeTokens, dark: tokens.dark }
        : { light: tokens.light, dark: nextThemeTokens };

    latest.current = next;
    setDraft(next);
    previewCustomTokens(next, owner);
  };

  const discard = () => {
    latest.current = null;
    setDraft(null);
    endCustomTokenPreview(owner);
  };

  const save = () => {
    if (draft === null) return;

    const sent = draft;
    const patch = customTokensPatch(sent, customTokens, hasLegacyCustomTokens);

    // Edits made while the save was in flight stay on screen, unsaved.
    void onSave(patch).then(
      () => {
        if (latest.current === sent) discard();
      },
      () => undefined,
    );
  };

  return (
    <div className="palette-editor">
      <p className="settings-hint text-faint">
        Starts from {presetLabel}. Light and dark custom colours save separately so customising one
        theme never affects the other.
      </p>
      <div className="palette-editor-tabs">
        <Tabs
          items={THEME_TABS}
          value={editingTheme}
          label="Theme to customise"
          onValueChange={(value) => {
            if (value === "light" || value === "dark") setSelectedTheme(value);
          }}
        />
        {editingTheme === activeTheme ? null : (
          <p className="settings-hint text-muted">
            Editing {editingTheme} colours while Smartfire is in {activeTheme} mode. The preview
            below shows {editingTheme} mode.
          </p>
        )}
      </div>
      <PalettePreview scheme={editingTheme} />
      {PALETTE_FIELD_GROUPS.map((group) => (
        <fieldset key={group.title} className="palette-editor-group">
          <legend className="palette-editor-group-title">{group.title}</legend>
          {group.fields.map((field) => (
            <ColourField
              key={`${editingTheme}-${field.token}`}
              field={field}
              colour={toHex(colours[editingTheme].get(field.token) ?? { r: 0, g: 0, b: 0 })}
              custom={themeTokens[field.token] !== undefined}
              disabled={disabled}
              onChange={(colour) => editTheme(setFieldColour(themeTokens, field, colour))}
              onReset={() => editTheme(resetField(themeTokens, field))}
            />
          ))}
        </fieldset>
      ))}
      <ContrastList theme={editingTheme} results={contrastReport(colours[editingTheme])} />
      <div className="palette-editor-actions">
        <Button
          variant="primary"
          disabled={!dirty}
          loading={disabled && dirty}
          loadingLabel="Saving"
          onClick={save}
        >
          Save colours
        </Button>
        <Button variant="ghost" disabled={!dirty || disabled} onClick={discard}>
          Discard changes
        </Button>
        <Button
          variant="secondary"
          icon="rotate-ccw"
          disabled={!themeCustomised || disabled}
          onClick={() => editTheme({})}
        >
          Reset {editingTheme} to {presetLabel}
        </Button>
        {dirty ? (
          <span className="palette-editor-status text-muted" role="status">
            Unsaved changes
          </span>
        ) : null}
      </div>
    </div>
  );
}

/** One colour: a native picker, its hex for typing or pasting, and a reset to the preset's. */
function ColourField({
  field,
  colour,
  custom,
  disabled,
  onChange,
  onReset,
}: {
  readonly field: PaletteField;
  readonly colour: string;
  readonly custom: boolean;
  readonly disabled: boolean;
  readonly onChange: (colour: string) => void;
  readonly onReset: () => void;
}) {
  const id = useId();
  const [text, setText] = useState(colour);
  const [shown, setShown] = useState(colour);
  const [edited, setEdited] = useState(false);
  const [invalid, setInvalid] = useState(false);

  // A colour from elsewhere (the picker, a reset, another device) replaces what was typed.
  if (shown !== colour) {
    setShown(colour);
    setText(colour);
    setEdited(false);
    setInvalid(false);
  }

  const take = (hex: string, explicit: boolean) => {
    // Already shown as typed: the colour coming back mustn't rewrite the field.
    setShown(hex);

    if (hex !== colour || (explicit && !custom)) onChange(hex);
  };

  /** On leaving the field or Enter: a short hex is expanded, anything incomplete is pointed out. */
  const settle = () => {
    const hex = normalizeHex(text);

    if (hex === null) {
      setInvalid(true);

      return;
    }

    const wasEdited = edited;

    setEdited(false);
    setText(hex);
    take(hex, wasEdited);
  };

  return (
    <div className="palette-field" data-custom={custom || undefined}>
      <input
        id={id}
        type="color"
        className="palette-field-swatch"
        value={colour}
        disabled={disabled}
        aria-describedby={`${id}-hint`}
        onChange={(event) => onChange(event.target.value)}
      />
      <span className="palette-field-text">
        <label htmlFor={id} className="palette-field-label">
          {field.label}
        </label>
        <span id={`${id}-hint`} className="palette-field-hint text-faint">
          {field.hint}
          {custom ? <span className="palette-field-custom"> · Custom colour</span> : null}
        </span>
      </span>
      <span className="palette-field-hex">
        <input
          className={`input palette-field-hex-input${invalid ? " is-error" : ""}`}
          value={text}
          disabled={disabled}
          spellCheck={false}
          autoComplete="off"
          autoCapitalize="off"
          aria-label={`${field.label} hex value`}
          aria-invalid={invalid || undefined}
          aria-describedby={invalid ? `${id}-error` : undefined}
          onChange={(event) => {
            const typed = event.target.value;

            setText(typed);
            setEdited(true);
            setInvalid(false);

            // Only a whole six-digit colour shows while typing: "#123" may be the start of more.
            if (FULL_HEX.test(typed.trim())) {
              const normalized = normalizeHex(typed);

              if (normalized !== null) take(normalized, true);
            }
          }}
          onBlur={settle}
          onKeyDown={(event: KeyboardEvent<HTMLInputElement>) => {
            if (event.key !== "Enter") return;

            event.preventDefault();
            settle();
          }}
        />
        {invalid ? (
          <span id={`${id}-error`} className="settings-error" role="alert">
            Use a six- or three-digit hex colour, such as #4f46e5.
          </span>
        ) : null}
      </span>
      <Button
        variant="ghost"
        size="sm"
        className="palette-field-reset"
        disabled={!custom || disabled}
        aria-label={`Reset ${field.label} to the preset`}
        onClick={onReset}
      >
        Reset
      </Button>
    </div>
  );
}

/** "Meets 4.5:1", or "Below 4.5:1". */
function verdict(result: ContrastResult): string {
  return result.passes ? `Meets ${result.minimum}:1` : `Below ${result.minimum}:1`;
}

/** Each text and UI pair's WCAG 2 ratio for the edited theme, with pairs under AA called out. */
function ContrastList({
  theme,
  results,
}: {
  readonly theme: PaletteTheme;
  readonly results: readonly ContrastResult[];
}) {
  const titleId = useId();
  const low = results.filter((result) => !result.passes).length;

  return (
    <section className="palette-contrast" aria-labelledby={titleId}>
      <h3 id={titleId} className="palette-editor-group-title">
        Contrast ({theme})
      </h3>
      <p className="settings-hint" aria-live="polite" data-low={low > 0 || undefined}>
        {low === 0
          ? "Every pair meets WCAG AA."
          : `${low} of ${results.length} pairs are below WCAG AA and may be hard to read. You can still save.`}
      </p>
      <ul className="palette-contrast-list">
        {results.map((result) => (
          <li
            key={`${result.foreground} ${result.background}`}
            className="palette-contrast-row"
            data-low={!result.passes || undefined}
          >
            <span className="palette-contrast-name">{result.label}</span>
            <span className="palette-contrast-ratio">{formatRatio(result.ratio)}</span>
            <span className="palette-contrast-verdict">
              {result.passes ? null : <Icon name="alert" size={14} />}
              {verdict(result)}
            </span>
          </li>
        ))}
      </ul>
    </section>
  );
}

/** A sidebar and a few messages in the colours of `scheme`: selection, a mention and buttons. */
function PalettePreview({ scheme }: { readonly scheme: PaletteTheme }) {
  return (
    <figure
      className="palette-preview"
      data-scheme={scheme}
      aria-label={`Preview (${scheme} theme): a selected conversation, a mention and buttons in these colours`}
    >
      <span className="palette-preview-sidebar" aria-hidden>
        <span className="palette-preview-row"># general</span>
        <span className="palette-preview-row" data-selected>
          # launch-planning
        </span>
        <span className="palette-preview-row"># design</span>
      </span>
      <span className="palette-preview-pane" aria-hidden>
        <span className="palette-preview-message">
          <span className="palette-preview-name">Maya Okafor</span>
          <span className="palette-preview-time">10:42 AM</span>
          <span className="palette-preview-text">
            Notes are in <span className="palette-preview-link">the brief</span>.
          </span>
        </span>
        <span className="palette-preview-message palette-preview-mention">
          <span className="palette-preview-name">Sam Lee</span>
          <span className="palette-preview-time">10:44 AM</span>
          <span className="palette-preview-text">
            <span className="palette-preview-at">@Riel</span> can you sign off today?
          </span>
        </span>
        <span className="palette-preview-actions">
          <span className="palette-preview-button">Approve</span>
          <span className="palette-preview-danger">Decline</span>
        </span>
      </span>
    </figure>
  );
}
