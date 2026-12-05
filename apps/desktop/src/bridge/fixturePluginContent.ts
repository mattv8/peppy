// Fixture-only WhatsApp trees. They are the output of the real companion main.js (peppy-plugins/plugins/whatsapp)
// run through the plugin SDK harness with the fixture's WhatsApp conversations as host data.
// The WhatsApp icon in fixturePluginIcons.ts mirrors the companion plugin's icon.png; don't regenerate it.
import type { UiTree } from "@peppy/desktop-ui/bridge-contracts";

export const FIXTURE_WHATSAPP_VIEW_TREE: UiTree = {
  version: 1,
  root: {
    type: "stack",
    children: [
      {
        type: "list",
        items: [
          {
            id: "conv-wa-ana",
            title: "Ana Ruiz",
            badge: {
              text: "2",
              tone: "info"
            },
            actionId: "open-conversation"
          },
          {
            id: "conv-wa-weekend",
            title: "Weekend plans",
            subtitle: "Group",
            badge: {
              text: "5",
              tone: "info"
            },
            actionId: "open-conversation"
          },
          {
            id: "conv-wa-bakery",
            title: "Bakery orders",
            actionId: "open-conversation"
          }
        ]
      }
    ]
  }
};

export const FIXTURE_WHATSAPP_CHAT_INFO_TREES: Record<string, UiTree> = {
  "conv-wa-ana": {
  version: 1,
  root: {
    type: "stack",
    children: [
      {
        type: "keyValue",
        items: [
          {
            label: "Network",
            value: "WhatsApp"
          },
          {
            label: "Participants",
            value: "Ana Ruiz"
          },
          {
            label: "Messages in latest page",
            value: "4"
          }
        ]
      }
    ]
  }
},
  "conv-wa-weekend": {
  version: 1,
  root: {
    type: "stack",
    children: [
      {
        type: "keyValue",
        items: [
          {
            label: "Network",
            value: "WhatsApp"
          },
          {
            label: "Participants",
            value: "Ben Okafor, Mina Torres"
          },
          {
            label: "Messages in latest page",
            value: "4"
          }
        ]
      }
    ]
  }
},
  "conv-wa-bakery": {
  version: 1,
  root: {
    type: "stack",
    children: [
      {
        type: "keyValue",
        items: [
          {
            label: "Network",
            value: "WhatsApp"
          },
          {
            label: "Participants",
            value: "Rivera Bakery"
          },
          {
            label: "Messages in latest page",
            value: "2"
          }
        ]
      }
    ]
  }
},
};

/** Chat info for a conversation that is not WhatsApp. */
export const FIXTURE_WHATSAPP_NOT_WHATSAPP_TREE: UiTree = {
  version: 1,
  root: {
    type: "text",
    text: "Chat info is available for WhatsApp conversations.",
    muted: true
  }
};

/** Chat info when no conversation is open. */
export const FIXTURE_WHATSAPP_NO_CONVERSATION_TREE: UiTree = {
  version: 1,
  root: {
    type: "empty",
    title: "No conversation open"
  }
};
