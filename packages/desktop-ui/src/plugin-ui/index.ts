// Plugin UI renderer for desktop plugin trees: host frame, tree nodes, validation and icons.
export { PluginTree, type PluginTreeProps } from "./PluginTree";
export { PluginFrame, type PluginFrameProps, type PluginFrameStatus } from "./PluginFrame";
export { PluginSurface, LOADING_DELAY_MS, type PluginSurfaceProps, type StaleOutcome } from "./PluginSurface";
export { validateUiTree, type TreeCheck } from "./validateTree";
export { domId, frameIds } from "./domId";
export { stopReasonText } from "./frameCopy";
export { pluginIcon, isPluginIconSrc } from "./icons";
