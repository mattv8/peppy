// Compile-time checks for the typed phone rules host calls (`pnpm typecheck` compiles this file).
// It is never run: the harness tests load plugin sources, not this file.
import type { PhoneRulesGetResult } from "../types/peppy.js";

export function readPhoneRules(gatewayId: string): PhoneRulesGetResult {
  // @ts-expect-error the gateway id must be a string
  peppy.host.call("phone.rules.get", { gatewayId: 1 });
  return peppy.host.call("phone.rules.get", { gatewayId });
}

export function listConversations(): unknown {
  return peppy.host.call("conversations.list", { limit: 5 });
}
