// Hello: a sample Peppy plugin. It shows one view, one conversation tab, one composer action
// and a settings section. It uses only the peppy global; there are no imports.

const NAME_KEY = "name";

function savedName() {
  return peppy.storage.get(NAME_KEY) ?? "there";
}

peppy.register({
  views: {
    hello: {
      render() {
        const { items } = peppy.host.call("conversations.list", { limit: 5 });
        const body =
          items.length === 0
            ? peppy.ui.empty("No conversations", "Conversations you receive will appear here.")
            : peppy.ui.list(
                items.map((item) => ({
                  id: item.id,
                  title: item.title,
                  subtitle: item.group ? "Group" : undefined,
                  trailing: item.unread > 0 ? String(item.unread) : undefined,
                  actionId: "open-conversation",
                })),
              );
        return peppy.ui.tree(peppy.ui.stack([peppy.ui.heading(2, "Recent conversations"), body]));
      },
      action(ctx, event) {
        if (event.type === "click" && event.id === "open-conversation" && event.itemId) {
          return { kind: "open", conversationId: event.itemId };
        }
        return { kind: "none" };
      },
    },
  },

  conversationTabs: {
    notes: {
      render(ctx) {
        if (!ctx.conversationId) {
          return peppy.ui.tree(peppy.ui.empty("No conversation open"));
        }
        const page = peppy.host.call("messages.page", { conversationId: ctx.conversationId, limit: 5 });
        return peppy.ui.tree(
          peppy.ui.stack([
            peppy.ui.heading(3, "Notes"),
            peppy.ui.keyValue([{ label: "Messages checked", value: String(page.items.length) }]),
            peppy.ui.text("This tab reads nothing it saves and sends nothing.", { muted: true }),
          ]),
        );
      },
      action() {
        return { kind: "none" };
      },
    },
  },

  composerActions: {
    greet: {
      render() {
        return peppy.ui.tree(
          peppy.ui.stack([
            peppy.ui.heading(3, "Greetings"),
            peppy.ui.row([peppy.ui.button("greet-hello", "Hello"), peppy.ui.button("greet-thanks", "Thanks")], {
              gap: "small",
            }),
          ]),
        );
      },
      action(ctx, event) {
        if (event.type !== "click") {
          return { kind: "none" };
        }
        if (event.id === "greet-hello") {
          return { kind: "insert", text: `Hello ${savedName()}!` };
        }
        if (event.id === "greet-thanks") {
          return { kind: "insert", text: `Thanks, ${savedName()}.` };
        }
        return { kind: "none" };
      },
    },
  },

  settings: {
    render() {
      const current = peppy.storage.get(NAME_KEY) ?? "";
      return peppy.ui.tree(
        peppy.ui.form("save-name", "Save", [
          peppy.ui.textInput("name", "Your name", { value: current, placeholder: "For example, Sam", maxLength: 64 }),
        ]),
      );
    },
    action(ctx, event) {
      if (event.type !== "submit") {
        return { kind: "none" };
      }
      const name = String(event.values.name ?? "").trim();
      if (name === "") {
        return { kind: "notice", tone: "warning", text: "Enter a name first." };
      }
      peppy.storage.set(NAME_KEY, name);
      return { kind: "notice", tone: "info", text: "Saved." };
    },
  },
});
