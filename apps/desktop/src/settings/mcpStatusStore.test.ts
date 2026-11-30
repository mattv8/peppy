import { renderHook } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { McpDeviceStatus } from "@peppy/desktop-ui/bridge-contracts";
import { clearMcpStatus, publishMcpStatus, useMcpStatus } from "./mcpStatusStore";

// The fetch never settles, so only the cached value can be observed.
vi.mock("../bridge/bridge", () => ({
  bridge: { mcp_status: () => new Promise<never>(() => undefined) },
}));

const status = (label: string) => ({ label }) as unknown as McpDeviceStatus;

describe("mcpStatusStore", () => {
  it("seeds from the cached status for the same session", () => {
    publishMcpStatus("session-seeded", status("seeded"));

    const { result } = renderHook(() => useMcpStatus("session-seeded"));

    expect(result.current).toEqual(status("seeded"));
  });

  it("drops a cleared session so a reused key does not show the old status", () => {
    publishMcpStatus("session-cleared", status("old vault"));
    clearMcpStatus("session-cleared");

    const { result } = renderHook(() => useMcpStatus("session-cleared"));

    expect(result.current).toBeNull();
  });

  it("evicts other sessions' cached statuses when the active session changes", () => {
    publishMcpStatus("session-previous", status("previous"));
    publishMcpStatus("session-current", status("current"));

    const { result } = renderHook(() => useMcpStatus("session-current"));

    expect(result.current).toEqual(status("current"));
    const previous = renderHook(() => useMcpStatus("session-previous"));
    expect(previous.result.current).toBeNull();
  });
});
