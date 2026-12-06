import type { PeppyRegistration } from "../types/peppy.js";

export const registration = {
  messageActions: {
    interactive: {
      run: () => ({ kind: "render", tree: { version: 1, root: { type: "divider" } } }),
      action: (_ctx, _event) => ({ kind: "none" }),
    },
    simple: { run: () => ({ kind: "none" }) },
  },
} satisfies PeppyRegistration;
