// Test plugin for the runtime. The render context's locale selects a hostile or happy behaviour.
peppy.register({
  views: {
    inbox: {
      render(ctx) {
        switch (ctx.locale) {
          case "loop":
            for (;;) {}
          case "recurse":
            return (function recurse(n) { return recurse(n + 1) + 1; })(0);
          case "bomb": {
            const kept = [];
            for (;;) kept.push(new ArrayBuffer(4 * 1048576));
          }
          case "huge":
            return peppy.ui.tree(peppy.ui.text("x".repeat(300 * 1024)));
          case "throw":
            throw new Error("boom");
          case "denied":
            try {
              peppy.host.call("nope", {});
              return peppy.ui.tree(peppy.ui.text("no error"));
            } catch (error) {
              return peppy.ui.tree(peppy.ui.text(error.name + ":" + error.code));
            }
          case "slow":
            return peppy.ui.tree(peppy.ui.text(String(peppy.storage.get("slow"))));
          case "spin": {
            let total = 0;
            for (let i = 0; i < 200000; i++) total += i;
            return peppy.ui.tree(peppy.ui.text(String(total)));
          }
          default:
            return peppy.ui.tree(
              peppy.ui.stack([peppy.ui.heading(2, "Inbox"), peppy.ui.text("locale " + ctx.locale)]),
            );
        }
      },
      action(ctx, event) {
        if (event.id === "storage") {
          return { kind: "notice", tone: "info", text: String(peppy.storage.get("slow")) };
        }
        if (event.id === "invalid") return { kind: "notice", tone: "info", text: "x".repeat(281) };
        return { kind: "render", tree: peppy.ui.tree(peppy.ui.text("clicked " + event.id)) };
      },
    },
  },
  conversationTabs: {
    notes: {
      render() {
        const saved = peppy.storage.get("note");
        return peppy.ui.tree(peppy.ui.text(saved === null ? "empty" : saved));
      },
      action(ctx, event) {
        peppy.storage.set("note", event.id);
        return { kind: "notice", tone: "info", text: "saved" };
      },
    },
  },
  messageActions: {
    translate: {
      run(ctx) {
        if (ctx.locale === "slow") return { kind: "copy", text: String(peppy.storage.get("slow")) };
        if (ctx.locale === "invalid") return { kind: "unknown" };
        const current = peppy.host.call("context.current", {});
        return { kind: "copy", text: ctx.message.body + ":" + current.surface.kind };
      },
    },
  },
  composerActions: {
    templates: {
      render() {
        return peppy.ui.tree(peppy.ui.button("insert", "Insert"));
      },
      action(_ctx, event) {
        if (event.id === "large-attachment") {
          return {
            kind: "attach",
            name: "fixture.png",
            mediaType: "image/png",
            bytesBase64: "AAAA".repeat(83 * 1024),
          };
        }
        return { kind: "insert", text: "Hello" };
      },
    },
  },
  settings: {
    render() {
      const response = peppy.fetch("https://api.example.com/status", { method: "GET" });
      return peppy.ui.tree(peppy.ui.text(String(response.status) + " " + response.bodyText));
    },
  },
});
