import type { GatewayAvailability } from "@peppy/desktop-ui/bridge-contracts";
import { Check, ChevronDown, Clock, Loader2, Radio, TriangleAlert } from "@peppy/desktop-ui";
import { createPortal } from "react-dom";
import { useEffect, useId, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent as ReactKeyboardEvent, type ReactNode } from "react";
import "./GatewayPicker.css";

export type GatewayPickerOption = {
  value: string;
  name: string;
  simLabel?: string;
  statusLabel?: string;
  simulated?: boolean;
  availability?: GatewayAvailability;
  disabled?: boolean;
  /** Why a disabled option is listed: it stays focusable and announced, but cannot be chosen. */
  disabledReason?: string;
  gatewayId?: string;
  simId?: string;
};

export type GatewayPickerProps = {
  options: GatewayPickerOption[];
  value: string;
  placeholder: string;
  disabled?: boolean;
  onChange(value: string): void;
  describedBy?: string;
  valueStatusOverride?: { label: string; availability: GatewayAvailability; title?: string };
};

export type GatewayPickerMode = "static" | "picker";
export type RouteBadgePart = "device" | "simulated";

type PopupPosition = Pick<CSSProperties, "top" | "left" | "width" | "maxHeight" | "transform">;

const TYPEAHEAD_RESET_MS = 500;
const POPUP_GAP_PX = 6;
const VIEWPORT_GUTTER_PX = 8;
const PREFERRED_POPUP_HEIGHT_PX = 280;

function findOption(options: readonly GatewayPickerOption[], value: string) {
  return options.find((option) => option.value === value);
}

export function gatewayPickerMode(options: readonly GatewayPickerOption[], value: string): GatewayPickerMode {
  const selected = findOption(options, value);
  return options.length > 1 || (!selected && options.length > 0) ? "picker" : "static";
}

export function hiddenTriggerBadges(options: readonly GatewayPickerOption[], selected: GatewayPickerOption | undefined, statusOverride?: GatewayPickerProps["valueStatusOverride"]): ReadonlySet<RouteBadgePart> {
  const hidden = new Set<RouteBadgePart>();
  if (!selected || gatewayPickerMode(options, selected.value) !== "picker") return hidden;
  if (selected.simulated) hidden.add("simulated");
  const hasSim = Boolean(selected.simLabel && selected.simLabel !== selected.statusLabel);
  const hasStatus = Boolean(statusOverride || selected.statusLabel);
  const singleDevice = options.length > 0 && selected.gatewayId !== undefined && options.every((option) => option.gatewayId === selected.gatewayId && option.name === selected.name);
  if (hasSim && hasStatus && singleDevice) hidden.add("device");
  return hidden;
}

/** Options a user can move to: enabled ones, and blocked ones that explain why (never committable). */
function isNavigable(option: GatewayPickerOption) {
  return !option.disabled || option.disabledReason !== undefined;
}

function firstEnabledOption(options: GatewayPickerOption[]) {
  return options.find(isNavigable);
}

function statusIcon(availability: GatewayAvailability | undefined): ReactNode {
  if (availability === "connected") return <Check aria-hidden size={12} />;
  if (availability === "delayed") return <Clock aria-hidden size={12} />;
  if (availability === "setting_up") return <Loader2 className="busy-indicator-icon" data-motion="live" aria-hidden size={12} />;
  if (availability === "unknown" || availability === "capabilities_unknown") return <Radio aria-hidden size={12} />;
  if (availability && availability !== "offline") return <TriangleAlert aria-hidden size={12} />;
  return null;
}

function optionSearchText(option: GatewayPickerOption) {
  return [option.name, option.simLabel, option.statusLabel].filter(Boolean).join(" ").toLocaleLowerCase();
}

function nextEnabledOption(options: GatewayPickerOption[], activeValue: string | undefined, direction: 1 | -1) {
  const startIndex = Math.max(0, options.findIndex((option) => option.value === activeValue));
  for (let offset = 1; offset <= options.length; offset += 1) {
    const option = options[(startIndex + (offset * direction) + options.length) % options.length];
    if (isNavigable(option)) return option;
  }
  return undefined;
}

function optionReasonId(listboxId: string, value: string) {
  return `${optionId(listboxId, value)}-reason`;
}

function optionId(listboxId: string, value: string) {
  return `${listboxId}-option-${encodeURIComponent(value)}`;
}

export function routeBadges(option: GatewayPickerOption, id?: string, statusOverride?: GatewayPickerProps["valueStatusOverride"], hidden?: ReadonlySet<RouteBadgePart>) {
  const showSim = option.simLabel && option.simLabel !== option.statusLabel;
  const statusBadge = statusOverride ?? (option.statusLabel ? { label: option.statusLabel } : undefined);
  const statusAvailability = statusOverride?.availability ?? option.availability;
  return (
    <span id={id} data-gateway-badges>
      {hidden?.has("device") ? <span className="sr-only" data-route-hidden="device">{option.name} </span> : <span data-route-badge="device">{option.name}</span>}
      {showSim && <span data-route-badge="sim">{option.simLabel}</span>}
      {statusBadge && <span data-route-badge="status" data-gateway-availability={statusAvailability} data-route-send-state={statusOverride ? "blocked" : undefined} title={statusOverride?.title ?? statusBadge.label}>{statusIcon(statusAvailability)}<span data-route-badge-label>{statusBadge.label}</span></span>}
      {option.simulated && (hidden?.has("simulated") ? <span className="sr-only" data-route-hidden="simulated"> Simulated</span> : <span data-route-badge="simulated">Simulated</span>)}
    </span>
  );
}

export function GatewayPicker({ options, value, placeholder, disabled = false, onChange, describedBy, valueStatusOverride }: GatewayPickerProps): React.JSX.Element {
  const triggerRef = useRef<HTMLButtonElement>(null);
  const popupRef = useRef<HTMLDivElement>(null);
  const typeaheadTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const typeaheadRef = useRef("");
  const listboxId = useId();
  const [open, setOpen] = useState(false);
  const [activeValue, setActiveValue] = useState<string>();
  const [popupPosition, setPopupPosition] = useState<PopupPosition>();
  const popupVisible = open && Boolean(popupPosition);
  const selected = findOption(options, value);
  const mode = gatewayPickerMode(options, value);
  const canOpen = mode === "picker" && !disabled && options.length > 0;
  const activeCandidate = findOption(options, activeValue ?? "");
  const active = activeCandidate && isNavigable(activeCandidate)
    ? activeCandidate
    : (selected && isNavigable(selected) ? selected : firstEnabledOption(options));
  const activeOptionId = active ? optionId(listboxId, active.value) : undefined;
  const summaryId = `${listboxId}-summary`;
  const describedByIds = [summaryId, describedBy].filter(Boolean).join(" ");

  const close = () => {
    setOpen(false);
    typeaheadRef.current = "";
    if (typeaheadTimerRef.current) clearTimeout(typeaheadTimerRef.current);
  };

  const openWith = (option: GatewayPickerOption | undefined) => {
    if (!canOpen) return;
    triggerRef.current?.focus();
    setActiveValue(option?.value ?? firstEnabledOption(options)?.value);
    setOpen(true);
  };

  const commit = (option: GatewayPickerOption | undefined) => {
    const matchingOption = option && findOption(options, option.value);
    if (!matchingOption || matchingOption.disabled) return;
    if (matchingOption.value !== value) onChange(matchingOption.value);
    close();
    triggerRef.current?.focus();
  };

  useEffect(() => () => {
    if (typeaheadTimerRef.current) clearTimeout(typeaheadTimerRef.current);
  }, []);

  useEffect(() => {
    if (!canOpen) {
      close();
      return;
    }
    if (open && (!activeCandidate || !isNavigable(activeCandidate))) setActiveValue(firstEnabledOption(options)?.value);
  }, [activeValue, canOpen, open, options]);

  useLayoutEffect(() => {
    if (!open) return;
    const positionPopup = () => {
      const rect = triggerRef.current?.getBoundingClientRect();
      if (!rect) return;
      const viewportWidth = window.innerWidth;
      const viewportHeight = window.innerHeight;
      const below = Math.max(0, viewportHeight - rect.bottom - VIEWPORT_GUTTER_PX - POPUP_GAP_PX);
      const above = Math.max(0, rect.top - VIEWPORT_GUTTER_PX - POPUP_GAP_PX);
      const placeAbove = below < Math.min(PREFERRED_POPUP_HEIGHT_PX, above) && above > below;
      const maxHeight = Math.min(placeAbove ? above : below, PREFERRED_POPUP_HEIGHT_PX);
      const width = Math.min(Math.max(rect.width, 220), viewportWidth - (VIEWPORT_GUTTER_PX * 2));
      setPopupPosition({
        top: placeAbove ? rect.top - POPUP_GAP_PX : rect.bottom + POPUP_GAP_PX,
        left: Math.max(VIEWPORT_GUTTER_PX, Math.min(rect.left, viewportWidth - width - VIEWPORT_GUTTER_PX)),
        width,
        maxHeight,
        transform: placeAbove ? "translateY(-100%)" : undefined,
      });
    };
    positionPopup();
    window.addEventListener("resize", positionPopup);
    const repositionOnExternalScroll = (event: Event) => {
      if (event.target instanceof Node && popupRef.current?.contains(event.target)) return;
      positionPopup();
    };
    document.addEventListener("scroll", repositionOnExternalScroll, true);
    const resizeObserver = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(positionPopup);
    if (triggerRef.current) resizeObserver?.observe(triggerRef.current);
    return () => {
      window.removeEventListener("resize", positionPopup);
      document.removeEventListener("scroll", repositionOnExternalScroll, true);
      resizeObserver?.disconnect();
    };
  }, [open]);

  useLayoutEffect(() => {
    if (!popupVisible || !activeOptionId) return;
    const activeOption = document.getElementById(activeOptionId);
    activeOption?.scrollIntoView?.({ block: "nearest" });
  }, [activeOptionId, popupVisible]);

  useEffect(() => {
    if (!open) return;
    const closeOutside = (event: PointerEvent) => {
      const target = event.target as Node;
      if (!triggerRef.current?.contains(target) && !popupRef.current?.contains(target)) close();
    };
    document.addEventListener("pointerdown", closeOutside);
    return () => document.removeEventListener("pointerdown", closeOutside);
  }, [open]);

  const handleKeyDown = (event: ReactKeyboardEvent<HTMLButtonElement>) => {
    const first = firstEnabledOption(options);
    const last = [...options].reverse().find(isNavigable);
    if (!open && ["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) {
      event.preventDefault();
      const selectedEnabled = selected && isNavigable(selected) ? selected : undefined;
      openWith(event.key === "Home" ? first : event.key === "End" ? last : selectedEnabled ?? first);
      return;
    }
    if (!open) return;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      setActiveValue(nextEnabledOption(options, active?.value, event.key === "ArrowDown" ? 1 : -1)?.value);
      return;
    }
    if (event.key === "Home" || event.key === "End") {
      event.preventDefault();
      setActiveValue((event.key === "Home" ? first : last)?.value);
      return;
    }
    const isSearchKey = event.key.length === 1 && !event.altKey && !event.ctrlKey && !event.metaKey && (event.key !== " " || Boolean(typeaheadRef.current));
    if (isSearchKey) {
      event.preventDefault();
      typeaheadRef.current += event.key.toLocaleLowerCase();
      if (typeaheadTimerRef.current) clearTimeout(typeaheadTimerRef.current);
      typeaheadTimerRef.current = setTimeout(() => { typeaheadRef.current = ""; }, TYPEAHEAD_RESET_MS);
      const match = options.find((option) => isNavigable(option) && optionSearchText(option).startsWith(typeaheadRef.current));
      if (match) setActiveValue(match.value);
      return;
    }
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      commit(active);
      return;
    }
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      close();
      return;
    }
    if (event.key === "Tab") {
      close();
      return;
    }
  };

  const popupHost = triggerRef.current?.closest<HTMLElement>(".theme-light, .theme-dark, .theme-system") ?? document.body;
  const popup = open && popupHost && popupPosition && (
    <div ref={popupRef} id={listboxId} role="listbox" aria-label="Phone routes" data-gateway-picker-popup style={popupPosition} onMouseDown={(event) => event.preventDefault()}>
      {options.map((option) => (
        <div
          key={option.value}
          id={optionId(listboxId, option.value)}
          role="option"
          aria-selected={option.value === value}
          aria-disabled={option.disabled || undefined}
          aria-describedby={option.disabledReason ? optionReasonId(listboxId, option.value) : undefined}
          data-gateway-id={option.gatewayId}
          data-sim-id={option.simId}
          data-gateway-availability={option.availability}
          data-gateway-choice={option.value}
          data-active={option.value === active?.value || undefined}
          onClick={() => commit(option)}
        >
          {routeBadges(option)}
          {option.disabledReason && <span id={optionReasonId(listboxId, option.value)} hidden>{option.disabledReason}</span>}
          {option.value === value && <Check aria-hidden size={14} />}
        </div>
      ))}
    </div>
  );

  return (
    <span data-gateway-picker data-route-mode={mode}>
      {/* disabled and describedBy apply only to picker mode's combobox; static mode relies on the host landmark's aria-describedby. */}
      {mode === "static" ? (
        selected ? routeBadges(selected, summaryId, valueStatusOverride) : (
          <span id={summaryId} data-gateway-badges>
            <span data-route-badge="status" data-gateway-availability="none"><span data-route-badge-label>{placeholder}</span></span>
          </span>
        )
      ) : <>
      <button
        ref={triggerRef}
        type="button"
        role="combobox"
        aria-label="Phone"
        aria-expanded={open}
        aria-haspopup="listbox"
        aria-controls={open ? listboxId : undefined}
        aria-activedescendant={open ? activeOptionId : undefined}
        aria-describedby={describedByIds}
        disabled={!canOpen}
        data-gateway-picker-trigger
        onClick={() => open ? close() : openWith(selected && !selected.disabled ? selected : undefined)}
        onKeyDown={handleKeyDown}
        onBlur={(event) => {
          const next = event.relatedTarget as Node | null;
          if (next && (triggerRef.current?.contains(next) || popupRef.current?.contains(next))) return;
          close();
        }}
      >
        {selected ? routeBadges(selected, summaryId, valueStatusOverride, hiddenTriggerBadges(options, selected, valueStatusOverride)) : <span id={summaryId} data-gateway-picker-placeholder>{placeholder}</span>}
        <ChevronDown aria-hidden size={14} />
      </button>
      {popup && createPortal(popup, popupHost)}
      </>}
    </span>
  );
}
