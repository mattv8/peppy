import { useCallback, useEffect, useRef, useState, type ReactElement } from "react";
import type { ActionResult, PluginActionRequest, PluginActionResult, PluginRenderResult, PluginSurfaceRequest, StopReason, SurfaceKind, UiEvent, UiTree } from "@peppy/generated/plugins";

/** Calls omit locale and theme: the desktop store adds the renderer's context (contracts-plugins.md §9). */
type SurfaceCall = Omit<PluginSurfaceRequest, "locale" | "theme">;
type ActionCall = Omit<PluginActionRequest, "locale" | "theme">;
import { frameIds } from "./domId";
import { PluginFrame, type PluginFrameStatus } from "./PluginFrame";
import { PluginTree } from "./PluginTree";
import { validateUiTree } from "./validateTree";

/** A result discarded because the session or account changed while it was in flight. Not a contract code. */
export type StaleOutcome = { status: "stale" };

/** The frame shows a loading indicator only when the request is still pending after this delay (ux.md §5). */
export const LOADING_DELAY_MS = 300;

export type PluginSurfaceProps = {
  plugin: { id: string; name: string; author?: string; iconDataUrl?: string };
  surface: SurfaceKind;
  /** Contribution id; the settings surface uses `"settings"`. */
  surfaceId: string;
  title: string;
  conversationId?: string;
  messageId?: string;
  compact?: boolean;
  /** `settings` draws only the heading row and body; the settings card owns the section (see PluginFrame). */
  variant?: "surface" | "settings";
  request(request: SurfaceCall): Promise<PluginRenderResult | StaleOutcome>;
  act(request: ActionCall): Promise<PluginActionResult | StaleOutcome>;
  /** Restarts the plugin natively. The surface requests it again only after this resolves. Rejects with `code: "stale"` when the session changed. */
  reload(pluginId: string): Promise<unknown>;
  openExternal?(url: string): void;
  onOpenSettings(): void;
  onRemove(): void;
  onClose?(): void;
  /** Receives every non-render action result (notice, copy, insert, attach, open, none). */
  onActionResult?(result: ActionResult): void;
};

type View = { status: PluginFrameStatus; tree?: UiTree; reason?: StopReason; code?: string };

const IDLE: View = { status: "idle" };
const isStale = (result: PluginRenderResult | PluginActionResult | StaleOutcome): result is StaleOutcome => result.status === "stale";

/** Maps a rejected reload to a frame error code. Raw bridge messages are never shown. */
const reloadFailureCode = (error: unknown): string => (typeof error === "object" && error !== null && "code" in error && error.code === "stale" ? "stale" : "unavailable");

/** Loads a plugin surface through the injected bridge calls and draws it inside a `PluginFrame`. */
export function PluginSurface(props: PluginSurfaceProps): ReactElement {
  const { plugin, surface, surfaceId, title, conversationId, messageId, compact, variant, request, act, reload, openExternal, onOpenSettings, onRemove, onClose, onActionResult } = props;
  const ids = frameIds(plugin.id, surface, surfaceId);
  const [view, setView] = useState<View>(IDLE);
  /** Bumped to request the surface again without changing its identity (after a reload or a stale action). */
  const [loadToken, setLoadToken] = useState(0);
  /** Set when the next request is a single refresh after a stale action; a stale refresh shows the stale error. */
  const refreshing = useRef(false);
  const generation = useRef(0);
  const latest = useRef(props);
  latest.current = props;

  useEffect(() => {
    const current = ++generation.current;
    const isCurrent = () => generation.current === current;
    const refresh = refreshing.current;
    refreshing.current = false;
    const timer = window.setTimeout(() => {
      if (isCurrent()) setView(previous => (previous.status === "idle" ? { status: "loading" } : previous));
    }, LOADING_DELAY_MS);
    const load = async (attempt: number): Promise<void> => {
      const result = await latest.current.request({ pluginId: plugin.id, surface: { kind: surface, id: surfaceId }, conversationId, messageId }).catch(
        (): PluginRenderResult => ({ status: "error", code: "unavailable", message: "" }),
      );
      if (!isCurrent()) return;
      if (isStale(result) && attempt === 0) return load(1);
      setView(isStale(result) ? { status: "error", code: "stale" } : viewFromRender(result));
    };
    if (!refresh) setView(IDLE);
    void load(refresh ? 1 : 0);
    return () => {
      generation.current += 1;
      window.clearTimeout(timer);
    };
    // The request key is the identity of this surface; callbacks are read through `latest`.
  }, [plugin.id, surface, surfaceId, conversationId, messageId, loadToken]);

  /** Restarts the plugin natively, then requests the surface again. The request never runs before the reload settles. */
  const onReload = async (): Promise<void> => {
    const started = generation.current;
    setView({ status: "loading" });
    try {
      await latest.current.reload(plugin.id);
    } catch (error) {
      if (generation.current === started) setView({ status: "error", code: reloadFailureCode(error) });
      return;
    }
    if (generation.current === started) setLoadToken(token => token + 1);
  };

  const onEvent = useCallback(
    async (event: UiEvent) => {
      const current = generation.current;
      const snapshot = latest.current;
      const result = await snapshot.act({ pluginId: plugin.id, surface: { kind: surface, id: surfaceId }, conversationId, messageId, event }).catch(
        (): PluginActionResult => ({ status: "error", code: "unavailable", message: "" }),
      );
      if (generation.current !== current) return;
      if (isStale(result)) {
        // Refresh the surface once. The action itself is never sent again.
        refreshing.current = true;
        setLoadToken(token => token + 1);
        return;
      }
      if (result.status === "ok" && result.result.kind === "render") {
        const checked = validateUiTree(result.result.tree);
        setView(checked.ok ? { status: "ready", tree: checked.tree } : { status: "error", code: "invalid_output" });
        return;
      }
      if (result.status === "ok") {
        // Read the latest callback: a slow result must reach the props current when it arrives.
        latest.current.onActionResult?.(result.result);
        return;
      }
      setView(viewFromAction(result));
    },
    [plugin.id, surface, surfaceId, conversationId, messageId],
  );

  return (
    <PluginFrame
      pluginId={plugin.id}
      pluginName={plugin.name}
      pluginAuthor={plugin.author}
      pluginIconDataUrl={plugin.iconDataUrl}
      surface={surface}
      surfaceId={surfaceId}
      title={title}
      compact={compact}
      variant={variant}
      status={view.status}
      stopReason={view.reason}
      errorCode={view.code}
      onReload={() => void onReload()}
      onOpenSettings={onOpenSettings}
      onRemove={onRemove}
      onClose={onClose}
    >
      {view.status === "ready" && view.tree ? <PluginTree tree={view.tree} scope={ids.scope} onEvent={event => void onEvent(event)} openExternal={openExternal} /> : null}
    </PluginFrame>
  );
}

function viewFromRender(result: PluginRenderResult): View {
  if (result.status === "stopped") return { status: "stopped", reason: result.reason };
  if (result.status === "error") return { status: "error", code: result.code };
  const checked = validateUiTree(result.tree);
  return checked.ok ? { status: "ready", tree: checked.tree } : { status: "error", code: "invalid_output" };
}

function viewFromAction(result: PluginActionResult): View {
  if (result.status === "stopped") return { status: "stopped", reason: result.reason };
  return { status: "error", code: result.status === "error" ? result.code : "unavailable" };
}
