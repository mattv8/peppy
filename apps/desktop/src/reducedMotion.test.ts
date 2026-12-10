import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../../..");
const sourceDirectories = ["packages/desktop-ui/src", "apps/desktop/src", "apps/web/src"];
const LIVE_STATUS_CLASSES = [
  "busy-indicator-icon",
  "attachment-storage-refresh-icon",
  "history-load-indicator",
  "typing-dots",
  "group-member-change-spinner",
  "tile-loading-icon",
  "tile-action-spinner",
  "lightbox-spinner",
  "media-play-trigger",
  "message-action-spinner",
  "connected-apps-spinning",
  "contacts-sync-icon",
  "browser-boot-spinner",
];
const LIVE_CLASS_PATTERN = new RegExp(`["'\`\\s.](${LIVE_STATUS_CLASSES.join("|")})["'\`\\s]`);
const spin = "animation-duration: var(--peppy-motion-live-spin, 1600ms)";
const contracts: Record<string, Record<string, string[]>> = {
  "packages/desktop-ui/src/styles.css": { "busy-indicator-spin": [".busy-indicator-icon", spin] },
  "apps/desktop/src/app.css": {
    "typing-dot": [".typing-dots i", "animation: typing-dot-reduced"],
    "typing-dot-reduced": [".typing-dots i", "animation: typing-dot-reduced"],
    "group-member-spin": [".group-member-change-spinner", spin],
    "message-history-reveal": ["#message-list[data-history-revealed]", "animation: none"],
  },
  "apps/desktop/src/contacts/contacts.css": { "contacts-sync-spin": [".contacts-sync-icon", spin] },
  "apps/desktop/src/connectors/connectors.css": { "connected-apps-spin": [".connected-apps-spinning", spin] },
  "apps/desktop/src/media/media-lightbox.css": { "lightbox-spin": [".lightbox-spinner", spin] },
  "apps/desktop/src/media/media-tile.css": {
    "tile-shimmer": ['[data-media-tile][data-state="loading"] .tile-body, [data-media-tile][data-sync="requesting"] .tile-held', "animation: none"],
    "tile-spin": [".tile-loading-icon, .tile-action-spinner", spin],
  },
  "apps/desktop/src/media/inline-media.css": {
    "inline-media-shimmer": ['[data-media-kind="video"] > .media-play-trigger[aria-busy="true"]::before', "animation: none"],
    "inline-media-spin": ['[data-media-kind="video"] > .media-play-trigger[aria-busy="true"]::after', spin],
  },
  "apps/desktop/src/reactions/reactions.css": {
    "reaction-bar-in": ["#message-reaction-bar", "animation: none"],
    "reaction-highlight-fade": ['[data-reaction-highlight="true"]', "animation: none"],
  },
  "apps/desktop/src/reactions/message-actions.css": { "message-action-spin": [".message-action-spinner", spin] },
  "apps/web/src/web.css": { "browser-spin": [".browser-boot-spinner", spin] },
};

function sourceFiles(directory: string, extension: ".css" | ".ts" | ".tsx", excludeTests = false): string[] {
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) return sourceFiles(path, extension, excludeTests);
    if (!path.endsWith(extension)) return [];
    if (excludeTests && /\.test\.(ts|tsx)$/.test(entry.name)) return [];
    return [path];
  });
}

function cssFiles(directory: string): string[] {
  return sourceFiles(directory, ".css");
}

function mediaBlocks(css: string, condition: RegExp): string[] {
  const clean = css.replace(/\/\*[\s\S]*?\*\//g, "");
  const blocks: string[] = [];
  const media = new RegExp(`@media\\s*[^{]*${condition.source}[^{]*\\{`, "g");
  for (const match of clean.matchAll(media)) {
    let depth = 1;
    let end = match.index + match[0].length;
    while (depth > 0 && end < clean.length) {
      if (clean[end] === "{") depth++;
      if (clean[end] === "}") depth--;
      end++;
    }
    blocks.push(clean.slice(match.index, end));
  }
  return blocks;
}

function reducedMotionBlocks(css: string): string[] {
  return mediaBlocks(css, /prefers-reduced-motion\s*:\s*reduce/);
}

function forcedColorsBlocks(css: string): string[] {
  return mediaBlocks(css, /forced-colors\s*:\s*active/);
}

function rule(blocks: string[], selector: string): string | undefined {
  const declarations = blocks
    .flatMap((block) => [...block.matchAll(/([^{}]+)\{([^{}]*)\}/g)])
    .filter((match) => match[1].trim() === selector)
    .map((match) => match[2].trim())
    .filter(Boolean);
  return declarations.length > 0 ? declarations.join("; ") : undefined;
}

describe("reduced motion CSS", () => {
  it("keeps transitions and scrolling disabled while exempting live animations", () => {
    const css = readFileSync(join(root, "packages/desktop-ui/src/peppy-tokens.css"), "utf8");
    expect(css).toContain("--peppy-motion-live-spin: 1600ms");
    const blocks = reducedMotionBlocks(css);
    expect(rule(blocks, "*,\n  *::before,\n  *::after")).toContain("transition: none !important");
    expect(rule(blocks, "*,\n  *::before,\n  *::after")).toContain("scroll-behavior: auto !important");
    expect(blocks.join("\n")).toContain(':not([data-motion="live"]):not([data-motion="live"] *)');
    expect(blocks.join("\n")).toContain("animation: none !important");
  });

  it("accounts for every keyframe with a reduced-motion rule in its stylesheet", () => {
    const discovered: string[] = [];
    for (const directory of sourceDirectories) {
      for (const path of cssFiles(join(root, directory))) {
        const css = readFileSync(path, "utf8");
        const filename = relative(root, path);
        for (const match of css.matchAll(/@keyframes\s+([\w-]+)/g)) {
          const key = `${filename}:${match[1]}`;
          discovered.push(key);
          const contract = contracts[filename]?.[match[1]];
          expect(contract, key).toBeDefined();
          if (contract) expect(rule(reducedMotionBlocks(css), contract[0]), key).toContain(contract[1]);
        }
      }
    }
    const expected = Object.entries(contracts).flatMap(([file, entries]) => Object.keys(entries).map((name) => `${file}:${name}`));
    expect(discovered.sort()).toEqual(expected.sort());
  });

  it("keeps typing accessible and preserves the spinner accent", () => {
    const app = readFileSync(join(root, "apps/desktop/src/app.css"), "utf8");
    const blocks = reducedMotionBlocks(app);
    expect(rule(blocks, ".history-load-indicator::before")).toContain(spin);
    expect(rule(blocks, ".typing-dots i:nth-child(2)")).toContain("320ms");
    expect(rule(blocks, ".typing-dots i:nth-child(3)")).toContain("640ms");
    const contrast = blocks.find((block) => block.includes("forced-colors: active") && block.includes("prefers-contrast: more"));
    expect(contrast).toBeDefined();
    expect(rule(contrast ? [contrast] : [], ".typing-dots i")).toMatch(/animation:\s*none;\s*opacity:\s*1/);
    const actions = readFileSync(join(root, "apps/desktop/src/reactions/message-actions.css"), "utf8");
    expect(rule(reducedMotionBlocks(actions), ".message-action-spinner")).not.toContain("border-top-color");
    expect(readFileSync(join(root, "apps/desktop/src/plugin-slots/plugin-slots.css"), "utf8")).not.toContain(".message-action-spinner");
  });

  it("keeps a contrasting spinner gap in forced-colors mode", () => {
    const app = readFileSync(join(root, "apps/desktop/src/app.css"), "utf8");
    const appSpinner = rule(forcedColorsBlocks(app), ".history-load-indicator::before");
    expect(appSpinner).toContain("border-color: CanvasText");
    expect(appSpinner).toContain("border-top-color: Canvas");

    const inlineMedia = readFileSync(join(root, "apps/desktop/src/media/inline-media.css"), "utf8");
    const videoSpinner = rule(
      forcedColorsBlocks(inlineMedia),
      '[data-media-kind="video"] > .media-play-trigger[aria-busy="true"]::after',
    );
    expect(videoSpinner).toContain("border-color: ButtonText");
    expect(videoSpinner).toContain("border-right-color: ButtonFace");

    const web = readFileSync(join(root, "apps/web/src/web.css"), "utf8");
    const webSpinner = rule(forcedColorsBlocks(web), ".browser-boot-spinner");
    expect(webSpinner).toContain("border-color: CanvasText");
    expect(webSpinner).toContain("border-right-color: Canvas");
  });

  it("marks every live spinner and typing indicator element with data-motion", () => {
    const missing: string[] = [];
    for (const directory of sourceDirectories) {
      const files = [...sourceFiles(join(root, directory), ".ts", true), ...sourceFiles(join(root, directory), ".tsx", true)];
      for (const path of files) {
        const lines = readFileSync(path, "utf8").split("\n");
        const filename = relative(root, path);
        lines.forEach((line, index) => {
          if (!LIVE_CLASS_PATTERN.test(line)) return;
          const windowText = lines.slice(index, index + 3).join(" ");
          if (!windowText.includes("data-motion") && !windowText.includes('dataset.motion = "live"')) {
            missing.push(`${filename}:${index + 1}`);
          }
        });
      }
    }
    expect(missing).toEqual([]);
  });
});
