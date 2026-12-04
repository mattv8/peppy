import type { SurfaceKind } from "@peppy/generated/plugins";

/** Stable DOM fragment for a plugin (and optionally one of its contributions): `com.example.notes` → `com_example_notes`, `notes` tab → `com_example_notes__notes`. */
export function domId(pluginId: string, contributionId?: string): string {
  const base = pluginId.replaceAll(".", "_");
  return contributionId ? `${base}__${contributionId}` : base;
}

export type FrameIds = {
  /** `plugin-<domId>-<surface>`: prefix for generated tree control ids. */
  scope: string;
  /** `plugin-frame-<domId>-<surface>`. */
  frameId: string;
  titleId: string;
  menuId: string;
  menuButtonId: string;
};

/** The settings surface has no contribution id of its own; every other surface uses its contribution id. */
export function frameIds(pluginId: string, surface: SurfaceKind, surfaceId: string): FrameIds {
  const id = domId(pluginId, surface === "settings" ? undefined : surfaceId);
  const scope = `plugin-${id}-${surface}`;
  const frameId = `plugin-frame-${id}-${surface}`;
  return {
    scope,
    frameId,
    titleId: `${frameId}-title`,
    menuId: `${frameId}-menu`,
    menuButtonId: `${frameId}-menu-button`,
  };
}

/** Node ids are `[A-Za-z0-9_-]`, so this only guards against a future relaxation of that pattern. */
export function controlDomId(scope: string, nodeId: string): string {
  return `${scope}-${nodeId.replace(/[^A-Za-z0-9_-]/g, "_")}`;
}
