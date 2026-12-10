import type { ReactElement, Ref, RefObject } from "react";
import { createContext, useContext, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import { formatPhoneInput, formatPhoneNumber, normalizePhoneNumber } from "./phone";
import { seedKey } from "./avatar";
import { ContactAvatar } from "./ContactAvatar";

export type RecipientChip = { id: string; label: string; avatarUrl?: string; avatarSeed?: string; avatarName?: string };
/** A contact phone offered while typing; `id` is the phone address that becomes the recipient. */
export type RecipientSuggestion = { id: string; rowId?: string; label: string; detail?: string; avatarUrl?: string; avatarSeed?: string; avatarName?: string };
export const RecipientSuggestionsContext = createContext<RefObject<(() => boolean) | null> | null>(null);
export type RecipientChipInputProps = {
  recipients: RecipientChip[];
  onCommit(ids: string[]): void;
  searchContacts?(query: string): Promise<RecipientSuggestion[]>;
  onSuggestionChosen?(suggestion: RecipientSuggestion): void;
  onPendingChange?(pending: boolean): void;
  hint?: string;
  inputLabel?: string;
  placeholder?: string;
  emptyPlaceholder?: string;
  listLabel?: string;
  chipsId?: string;
  hintId?: string;
  errorId?: string;
  id?: string;
  inputRef?: Ref<HTMLInputElement>;
  /** The text input's id, so an owning form's <label for> can name it. */
  inputId?: string;
  /** Names the text input by another element (its id), in place of the inputLabel text. */
  inputLabelledBy?: string;
  /** Marks the input invalid for an owning form's field error (aria-invalid). */
  invalid?: boolean;
  /** Extra description ids for the input, appended after the hint and error ids. */
  describedBy?: string;
  /** Shows the hint as visible muted text instead of screen-reader-only text. */
  hintVisible?: boolean;
  /** "standalone" draws its own bordered field; "inline" (default) is the composer's recipient rail. */
  variant?: "inline" | "standalone";
  maxRecipients?: number;
  onLimit?(): void;
  /** Each change discards the field's uncommitted text and suppresses blur-commit until the field is focused or typed in again. */
  discardSignal?: number;
};
type RecipientSuggestionRow = { suggestion: RecipientSuggestion; rowId: string };

function recipientSuggestionRows(suggestions: RecipientSuggestion[]): RecipientSuggestionRow[] {
  const occurrences = new Map<string, number>();
  return suggestions.map((suggestion) => {
    const content = suggestion.rowId ?? JSON.stringify([
      suggestion.id,
      suggestion.label,
      suggestion.detail ?? "",
      suggestion.avatarUrl ?? "",
      suggestion.avatarSeed ?? "",
      suggestion.avatarName ?? "",
    ]);
    const occurrence = occurrences.get(content) ?? 0;
    occurrences.set(content, occurrence + 1);
    return { suggestion, rowId: occurrence ? `${content}:${occurrence}` : content };
  });
}

function recipientSuggestionOptionId(listId: string, rowId: string): string {
  return `${listId}-recipient-${encodeURIComponent(rowId)}`;
}
function recipientLabel(label: string): string {
  return normalizePhoneNumber(label) ? formatPhoneNumber(label) : label;
}

function selectionForDigitCount(value: string, digits: number): number {
  if (!digits) return 0;
  let seen = 0;
  for (let index = 0; index < value.length; index += 1) {
    if (/\d/.test(value[index])) seen += 1;
    if (seen === digits) return index + 1;
  }
  return value.length;
}
export function RecipientChipInput({
  recipients,
  onCommit,
  searchContacts,
  onSuggestionChosen,
  onPendingChange,
  hint,
  inputLabel = "Recipients",
  placeholder = "Add",
  emptyPlaceholder = "Add phone number",
  listLabel = "Recipient list",
  chipsId,
  hintId,
  errorId,
  id,
  inputRef: externalInputRef,
  inputId,
  inputLabelledBy,
  invalid = false,
  describedBy,
  hintVisible = false,
  variant = "inline",
  maxRecipients,
  onLimit,
  discardSignal = 0,
}: RecipientChipInputProps): ReactElement {
  const inputRef = useRef<HTMLInputElement>(null);
  // A discarded token must not come back on the focus move that follows a close: blur-commit waits for the next focus or keystroke.
  const suppressBlurCommitRef = useRef(false);
  const chipsRef = useRef<HTMLUListElement>(null);
  const pendingFocusRef = useRef<{ target: string } | null>(null);
  const dismissSuggestionsRef = useContext(RecipientSuggestionsContext);
  const generatedId = useId();
  const resolvedChipsId = chipsId ?? `${generatedId}-recipient-chips`;
  const resolvedHintId = hintId ?? `${generatedId}-recipient-hint`;
  const resolvedErrorId = errorId ?? `${generatedId}-recipient-error`;
  const [value, setValue] = useState("");
  const [error, setError] = useState<string | null>(null);
  const pendingSelectionRef = useRef<number | null>(null);
  const skipBlurCommitRef = useRef(false);
  const [suggestions, setSuggestions] = useState<RecipientSuggestion[]>([]);
  const [activeSuggestion, setActiveSuggestion] = useState(0);
  const searchSeqRef = useRef(0);
  const suggestionListId = useId();
  const suggestionRows = recipientSuggestionRows(suggestions);
  useLayoutEffect(() => {
    if (!dismissSuggestionsRef) return;
    dismissSuggestionsRef.current = () => {
      if (!suggestions.length) return false;
      searchSeqRef.current += 1;
      setSuggestions([]);
      return true;
    };
    return () => { dismissSuggestionsRef.current = null; };
  }, [dismissSuggestionsRef, suggestions]);
  const recipientIds = recipients.map((recipient) => recipient.id).join("\n");
  const chosenRecipientIds = new Set(recipients.map((recipient) => recipient.id));
  const searchRef = useRef(searchContacts);
  searchRef.current = searchContacts;
  const canSearch = Boolean(searchContacts);
  const setInputRef = (node: HTMLInputElement | null) => {
    inputRef.current = node;
    if (typeof externalInputRef === "function") externalInputRef(node);
    else if (externalInputRef) externalInputRef.current = node;
  };

  useEffect(() => {
    const query = value.trim();
    const request = ++searchSeqRef.current;
    const search = searchRef.current;
    if (!canSearch || !search || !query) {
      setSuggestions([]);
      return;
    }
    const timer = setTimeout(() => {
      void search(query)
        .then((found) => {
          if (request !== searchSeqRef.current) return;
          const chosen = new Set(recipientIds.split("\n"));
          setSuggestions(found.filter((item) => !chosen.has(item.id)).slice(0, 20));
          setActiveSuggestion(0);
        })
        .catch(() => {
          if (request === searchSeqRef.current) setSuggestions([]);
        });
    }, 120);
    return () => clearTimeout(timer);
  }, [canSearch, value, recipientIds]);

  useEffect(() => {
    onPendingChange?.(Boolean(value));
  }, [onPendingChange, value]);
  useLayoutEffect(() => {
    const selection = pendingSelectionRef.current;
    if (selection === null || !inputRef.current) return;
    inputRef.current.setSelectionRange(selection, selection);
    pendingSelectionRef.current = null;
  }, [value]);
  useLayoutEffect(() => {
    const request = pendingFocusRef.current;
    if (!request) return;
    pendingFocusRef.current = null;
    const { target } = request;
    if (target === "input") {
      if (!inputRef.current) return;
      inputRef.current.focus();
    } else {
      const chip = Array.from(chipsRef.current?.querySelectorAll<HTMLElement>("[data-recipient-id]") ?? []).find((item) => item.dataset.recipientId === target);
      const button = chip?.querySelector<HTMLButtonElement>("[data-recipient-remove]");
      if (!button) return;
      button.focus();
    }
  });
  const requestFocus = (target: string) => {
    const request = { target };
    pendingFocusRef.current = request;
    queueMicrotask(() => {
      if (pendingFocusRef.current === request) pendingFocusRef.current = null;
    });
  };

  const chooseSuggestion = (suggestion: RecipientSuggestion) => {
    if (!chosenRecipientIds.has(suggestion.id) && maxRecipients !== undefined && recipients.length >= maxRecipients) {
      onLimit?.();
      return;
    }
    searchSeqRef.current += 1;
    setSuggestions([]);
    onSuggestionChosen?.(suggestion);
    if (!chosenRecipientIds.has(suggestion.id)) {
      if (inputRef.current === document.activeElement && maxRecipients !== undefined && recipients.length + 1 >= maxRecipients) requestFocus(suggestion.id);
      onCommit([...recipients.map((recipient) => recipient.id), suggestion.id]);
    }
    setError(null);
    setValue("");
    inputRef.current?.focus();
  };
  const commitTokens = (text: string, keepTrailing = false, fromBlur = false) => {
    const pieces = text.split(/[,;\n]/);
    const trailing = keepTrailing && !/[,;\n]$/.test(text) ? pieces.pop() ?? "" : "";
    if (trailing && /[^\d\s().+-]/.test(trailing)) {
      setError("Enter a complete phone number.");
      setValue(text);
      return;
    }
    const newIds = pieces.map((piece) => piece.trim()).filter(Boolean);
    const normalized = newIds.map(normalizePhoneNumber);
    if (normalized.some((recipientId) => !recipientId)) {
      setError("Enter a complete phone number.");
      setValue(text);
      return;
    }
    const existingIds = recipients.map((recipient) => recipient.id);
    const seen = new Set(existingIds.map((recipientId) => normalizePhoneNumber(recipientId) ?? recipientId));
    const newIdsToAppend = (normalized as string[]).filter((recipientId) => {
      if (seen.has(recipientId)) return false;
      seen.add(recipientId);
      return true;
    });
    const next = [...existingIds, ...newIdsToAppend];
    const trailingId = trailing.trim() ? normalizePhoneNumber(trailing.trim()) : null;
    if (maxRecipients !== undefined && next.length + (trailingId && !seen.has(trailingId) ? 1 : 0) > maxRecipients) {
      onLimit?.();
      setValue(text);
      return;
    }
    if (next.length !== recipients.length || next.some((recipientId, index) => recipientId !== recipients[index]?.id)) {
      if (!fromBlur && inputRef.current === document.activeElement && maxRecipients !== undefined && next.length >= maxRecipients && newIdsToAppend.length) requestFocus(newIdsToAppend[newIdsToAppend.length - 1]);
      onCommit(next);
    }
    setError(null);
    setValue(maxRecipients !== undefined && next.length >= maxRecipients ? "" : trailing.trim());
  };
  const updateValue = (nextValue: string, selectionStart: number | null, composing = false) => {
    if (composing) {
      setValue(nextValue);
      return;
    }
    const formatted = formatPhoneInput(nextValue);
    if (formatted !== nextValue && selectionStart !== null) {
      pendingSelectionRef.current = selectionForDigitCount(formatted, (nextValue.slice(0, selectionStart).match(/\d/g) ?? []).length);
    }
    setError(null);
    setValue(formatted);
  };

  useLayoutEffect(() => {
    if (!discardSignal) return;
    suppressBlurCommitRef.current = true;
    setValue("");
    setError(null);
  }, [discardSignal]);

  const rootClass = ["recipient-chip-input", variant === "standalone" ? "recipient-chip-input--standalone" : undefined].filter(Boolean).join(" ");
  const describedByIds = [resolvedHintId, error ? resolvedErrorId : undefined, describedBy].filter(Boolean).join(" ");

  const input = <input
      ref={setInputRef}
      id={inputId}
      aria-labelledby={inputLabelledBy}
      aria-label={inputLabel}
      aria-controls={suggestionRows.length ? suggestionListId : undefined}
      aria-activedescendant={suggestionRows.length ? recipientSuggestionOptionId(suggestionListId, suggestionRows[Math.min(activeSuggestion, suggestionRows.length - 1)].rowId) : undefined}
      aria-autocomplete={searchContacts ? "list" : undefined}
      aria-describedby={describedByIds}
      aria-invalid={error || invalid ? "true" : undefined}
      autoComplete="tel"
      inputMode="tel"
      placeholder={recipients.length ? placeholder : emptyPlaceholder}
      value={value}
      onChange={(event) => {
        suppressBlurCommitRef.current = false;
        updateValue(event.target.value, event.target.selectionStart, (event.nativeEvent as InputEvent).isComposing);
      }}
      onFocus={() => { suppressBlurCommitRef.current = false; }}
      onKeyDown={(event) => {
        if (event.nativeEvent.isComposing) return;
        if (suggestions.length && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
          event.preventDefault();
          setActiveSuggestion((current) => event.key === "ArrowDown" ? Math.min(current + 1, suggestions.length - 1) : Math.max(current - 1, 0));
        } else if (suggestions.length && event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          searchSeqRef.current += 1;
          setSuggestions([]);
        } else if (event.key === "Escape" && event.currentTarget.closest('[data-closable="true"]')) {
          setValue("");
          setError(null);
        } else if (event.key === "Enter" && suggestions.length && !normalizePhoneNumber(value)) {
          event.preventDefault();
          chooseSuggestion(suggestions[Math.min(activeSuggestion, suggestions.length - 1)]);
        } else if (event.key === "Enter") {
          event.preventDefault();
          commitTokens(value);
        } else if (event.key === "," || event.key === ";") {
          event.preventDefault();
          commitTokens(`${value}${event.key}`);
        } else if (event.key === "Backspace" && !value && recipients.length) {
          onCommit(recipients.slice(0, -1).map((recipient) => recipient.id));
        } else if (event.key === "Backspace" && event.currentTarget.selectionStart === event.currentTarget.selectionEnd && event.currentTarget.selectionStart && !/\d/.test(value[event.currentTarget.selectionStart - 1])) {
          let digitIndex = event.currentTarget.selectionStart - 1;
          while (digitIndex >= 0 && !/\d/.test(value[digitIndex])) digitIndex -= 1;
          if (digitIndex >= 0) {
            event.preventDefault();
            updateValue(`${value.slice(0, digitIndex)}${value.slice(digitIndex + 1)}`, digitIndex);
          }
        }
      }}
      onBlur={(event) => {
        if (suppressBlurCommitRef.current) return;
        const nextTarget = event.relatedTarget as HTMLElement | null;
        if (suggestions.length && !normalizePhoneNumber(value) && /[^\d\s().+-]/.test(value)) return;
        if (event.currentTarget.closest('[data-recipient-closing="true"]') || skipBlurCommitRef.current || nextTarget?.matches("[data-recipient-remove], #recipient-panel-close")) {
          skipBlurCommitRef.current = false;
          return;
        }
        commitTokens(value, false, true);
      }}
      onPaste={(event) => {
        // A paste is the user editing the field: it lifts a discard's blur-suppression even when it does not go through onChange.
        suppressBlurCommitRef.current = false;
        const pasted = event.clipboardData.getData("text");
        if (!/[,;\n]/.test(pasted)) return;
        event.preventDefault();
        commitTokens(`${value}${pasted}`, true);
      }}
    />;

  return <div className={rootClass} id={id} data-recipient-chip-input>
    <ul ref={chipsRef} id={resolvedChipsId} aria-label={listLabel} role={variant === "inline" ? "list" : undefined}>
      {recipients.map((recipient) => <li key={recipient.id} data-recipient-id={recipient.id} className="recipient-chip" role={variant === "inline" ? "listitem" : undefined}>
        <ContactAvatar seed={recipient.avatarSeed ?? seedKey(recipient.id)} photoDataUrl={recipient.avatarUrl} name={recipient.avatarName} size={18} className="recipient-avatar" />
        <span className="recipient-chip-label">{recipientLabel(recipient.label)}</span>
        <button type="button" data-recipient-remove aria-label={`Remove ${recipientLabel(recipient.label)}`} title={`Remove ${recipientLabel(recipient.label)}`} onPointerDown={() => { skipBlurCommitRef.current = true; }} onClick={() => {
          if (maxRecipients !== undefined && recipients.length >= maxRecipients && recipients.length - 1 < maxRecipients) requestFocus("input");
          onCommit(recipients.filter((item) => item.id !== recipient.id).map((item) => item.id));
          inputRef.current?.focus();
          skipBlurCommitRef.current = false;
        }}><X size={12} aria-hidden /></button>
      </li>)}
    </ul>
    {(maxRecipients === undefined || recipients.length < maxRecipients) && input}
    {suggestionRows.length > 0 && <ul id={suggestionListId} role="listbox" aria-label="Contact suggestions" className="recipient-suggestions" data-recipient-suggestions>
      {suggestionRows.map(({ suggestion, rowId }, index) => <li key={rowId} id={recipientSuggestionOptionId(suggestionListId, rowId)} role="option" aria-selected={index === activeSuggestion} data-suggestion-address={suggestion.id} onMouseDown={(event) => {
        event.preventDefault();
        chooseSuggestion(suggestion);
      }}>
        <ContactAvatar seed={suggestion.avatarSeed ?? seedKey(suggestion.id)} photoDataUrl={suggestion.avatarUrl} name={suggestion.avatarName} size={18} className="recipient-avatar" />
        <span className="recipient-suggestion-copy"><b>{suggestion.label}</b>{suggestion.detail && <small>{suggestion.detail}</small>}</span>
      </li>)}
    </ul>}
    <span id={resolvedHintId} className={hintVisible ? "recipient-chip-hint" : "sr-only"}>{hint}</span>
    {error && <span id={resolvedErrorId} className="recipient-error" role="alert">{error}</span>}
  </div>;
}
