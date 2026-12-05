// Fails when the production renderer bundle (apps/desktop/dist) contains fixture-only code or data.
// Run after `pnpm --filter @peppy/desktop build`. Usage: node apps/desktop/scripts/check-no-fixtures.mjs [dist-dir]
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const defaultDist = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../dist");
const dist = path.resolve(process.argv[2] ?? defaultDist);

// Strings that only the fixture bridge, its scenarios, plugin content or fixture data contain.
export const FIXTURE_MARKERS = [
  // Fixture conversation, contact and plugin ids.
  "conv-wa-ana",
  "conv-wa-weekend",
  "conv-wa-bakery",
  "conv-aurora",
  "conv-rcs-media",
  "com.example.notes",
  "com.example.translate",
  "pro.peppy.whatsapp",
  "org.sample.digest",
  // Fixture-only names and session data.
  "fixture-session",
  "fixture-login-",
  "Ana Ruiz",
  "Ben Okafor",
  "Table tools",
  "¡Sí, nos vemos allí!",
  // Fixture-only messages behind the scenario switches.
  "Connected apps couldn't be turned on.",
  "Connected apps can't be checked right now.",
  "The plugin stopped with an error.",
  "`consent-error`",
  "`logout-error`",
];

function bundleFiles(directory) {
  return fs.readdirSync(directory, { withFileTypes: true }).flatMap(entry => {
    const full = path.join(directory, entry.name);
    if (entry.isDirectory()) return bundleFiles(full);
    return /\.(?:js|html|css|json)$/.test(entry.name) ? [full] : [];
  });
}

/** Returns each marker found in `dist` with the files that contain it. */
export function findFixtureMarkers(distDirectory) {
  const files = bundleFiles(distDirectory).map(file => ({ file, text: fs.readFileSync(file, "utf8") }));
  return FIXTURE_MARKERS.flatMap(marker => {
    const hits = files.filter(({ text }) => text.includes(marker)).map(({ file }) => path.relative(distDirectory, file));
    return hits.length > 0 ? [{ marker, files: hits }] : [];
  });
}

if (import.meta.url === `file://${process.argv[1]}`) {
  if (!fs.existsSync(dist)) {
    console.error(`check-no-fixtures: ${dist} does not exist. Run pnpm --filter @peppy/desktop build first.`);
    process.exit(2);
  }
  const found = findFixtureMarkers(dist);
  if (found.length > 0) {
    for (const { marker, files } of found) console.error(`fixture marker ${JSON.stringify(marker)} in ${files.join(", ")}`);
    console.error(`check-no-fixtures: ${found.length} fixture marker(s) in the production bundle.`);
    process.exit(1);
  }
  console.log(`check-no-fixtures: no fixture markers in ${dist} (${FIXTURE_MARKERS.length} checked).`);
}
