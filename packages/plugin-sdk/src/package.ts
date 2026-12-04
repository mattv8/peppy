import { lstatSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { createHarness } from "./harness.js";
import { createZip } from "./zip.js";
import { LIMITS, checkRelativePath, imageMime, validateManifest } from "./validate.js";
import type { PluginManifest } from "../types/peppy.js";

export interface PackageFile {
  /** Forward-slash path relative to the package root. */
  readonly path: string;
  readonly absolutePath: string;
  readonly size: number;
}

export interface PackageCheck {
  readonly issues: string[];
  readonly manifest?: PluginManifest;
  readonly files: PackageFile[];
  /** Present only when `issues` is empty. */
  readonly zip?: Buffer;
}

/** Names left out of packages. Everything else in the folder is packed. */
const SKIPPED_NAMES = new Set([".git", "node_modules", ".DS_Store"]);
const ASSET_EXTENSIONS = [".png", ".jpg", ".jpeg", ".webp"];

/** Collision key: Unicode NFC and lower case, as the desktop store compares names. */
function foldName(path: string): string {
  return path.normalize("NFC").toLowerCase();
}

/** Reads the file's first bytes and checks the image magic numbers. */
function isImage(file: PackageFile): boolean {
  return imageMime(readFileSync(file.absolutePath)) !== undefined;
}

/** Lists the regular files under `root`, rejecting links and special files. */
export function collectFiles(root: string): { files: PackageFile[]; issues: string[] } {
  const files: PackageFile[] = [];
  const issues: string[] = [];

  const walk = (directory: string, prefix: string): void => {
    let entries: string[];
    try {
      entries = readdirSync(directory).sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
    } catch (error) {
      issues.push(`${prefix || "."}: cannot read the folder (${error instanceof Error ? error.message.split(",")[0] : "unknown error"})`);
      return;
    }
    for (const name of entries) {
      if (SKIPPED_NAMES.has(name)) {
        continue;
      }
      const absolutePath = join(directory, name);
      const path = prefix === "" ? name : `${prefix}/${name}`;
      const stats = lstatSync(absolutePath);
      if (stats.isSymbolicLink()) {
        issues.push(`${path}: symbolic links are not allowed`);
      } else if (stats.isDirectory()) {
        walk(absolutePath, path);
      } else if (stats.isFile()) {
        files.push({ path, absolutePath, size: stats.size });
      } else {
        issues.push(`${path}: only regular files are allowed`);
      }
    }
  };

  walk(root, "");
  return { files, issues };
}

/**
 * Checks a plugin folder the way `check` and `pack` need: the manifest, the package limits,
 * the names and assets, and that main.js loads and registers exactly the manifest's handlers.
 */
export function checkPackage(root: string): PackageCheck {
  const { files, issues } = collectFiles(root);
  const byPath = new Map(files.map((file) => [file.path, file]));

  if (files.length > LIMITS.fileCount) {
    issues.push(`package: ${files.length} files exceeds the limit of ${LIMITS.fileCount}`);
  }
  const unpacked = files.reduce((total, file) => total + file.size, 0);
  if (unpacked > LIMITS.unpackedBytes) {
    issues.push("package: unpacked size exceeds 40 MiB");
  }
  for (const file of files) {
    if (file.size > LIMITS.fileBytes) {
      issues.push(`${file.path}: larger than 4 MiB`);
    }
    const reason = checkRelativePath(file.path);
    if (reason) {
      issues.push(`${file.path}: name ${reason}`);
    }
  }
  const folded = new Map<string, string>();
  for (const file of files) {
    const key = foldName(file.path);
    const other = folded.get(key);
    if (other !== undefined) {
      issues.push(`${file.path}: collides with ${other} when case and Unicode are ignored`);
    }
    folded.set(key, file.path);
  }
  for (const file of files) {
    const parts = file.path.split("/");
    for (let depth = 1; depth < parts.length; depth += 1) {
      const prefix = parts.slice(0, depth).join("/");
      if (folded.has(foldName(prefix))) {
        issues.push(`${file.path}: needs ${prefix} to be a folder`);
      }
    }
  }

  const manifestFile = byPath.get("peppy-plugin.json");
  if (!manifestFile) {
    issues.push("peppy-plugin.json: missing from the package root");
    return { issues, files };
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(readFileSync(manifestFile.absolutePath, "utf8"));
  } catch (error) {
    issues.push(`peppy-plugin.json: ${error instanceof Error ? error.message : String(error)}`);
    return { issues, files };
  }
  const manifestIssues = validateManifest(parsed);
  issues.push(...manifestIssues);
  if (manifestIssues.length > 0) {
    return { issues, files };
  }
  const manifest = parsed as PluginManifest;

  if (manifest.icon !== undefined) {
    const icon = byPath.get(manifest.icon);
    if (!icon) {
      issues.push(`${manifest.icon}: manifest.icon names a file that is not in the package`);
    } else if (icon.size > LIMITS.iconBytes) {
      issues.push(`${manifest.icon}: icon is larger than 256 KiB`);
    } else if (!isImage(icon)) {
      issues.push(`${manifest.icon}: icon is not a PNG, JPEG or WebP image`);
    }
  }
  for (const file of files) {
    if (!file.path.startsWith("assets/")) {
      continue;
    }
    if (!ASSET_EXTENSIONS.some((extension) => file.path.toLowerCase().endsWith(extension))) {
      issues.push(`${file.path}: assets must be .png, .jpg, .jpeg or .webp`);
    } else if (!isImage(file)) {
      issues.push(`${file.path}: asset is not a PNG, JPEG or WebP image`);
    }
  }

  const main = byPath.get(manifest.main);
  if (!main) {
    issues.push(`${manifest.main}: manifest.main names a file that is not in the package`);
    return { issues, manifest, files };
  }
  if (main.size > LIMITS.sourceBytes) {
    issues.push(`${manifest.main}: main.js is larger than 1 MiB`);
    return { issues, manifest, files };
  }

  try {
    createHarness({ manifest, source: readFileSync(main.absolutePath, "utf8") });
  } catch (error) {
    issues.push(`${manifest.main}: ${error instanceof Error ? error.message : String(error)}`);
    return { issues, manifest, files };
  }

  if (issues.length > 0) {
    return { issues, manifest, files };
  }
  const zip = createZip(files.map((file) => ({ name: file.path, data: readFileSync(file.absolutePath) })));
  if (zip.length > LIMITS.packedBytes) {
    issues.push("package: packed size exceeds 20 MiB");
    return { issues, manifest, files };
  }
  return { issues, manifest, files, zip };
}
