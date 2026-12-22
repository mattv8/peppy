// Minimal ambient typings for the Node.js APIs this package uses. The package has no
// @types/node dependency (decisions.md, W1 scaffold review). Delete this file if @types/node
// is ever added. Keep it to the APIs actually used.

declare class Buffer extends Uint8Array {
  static from(data: string | ArrayLike<number> | ArrayBufferLike, encoding?: string): Buffer;
  static alloc(size: number): Buffer;
  static concat(list: readonly Uint8Array[]): Buffer;
  static byteLength(value: string, encoding?: string): number;
  writeUInt16LE(value: number, offset: number): number;
  writeUInt32LE(value: number, offset: number): number;
  readUInt16LE(offset: number): number;
  readUInt32LE(offset: number): number;
  equals(other: Uint8Array): boolean;
  subarray(start?: number, end?: number): Buffer;
  toString(encoding?: string): string;
}

interface ImportMeta {
  readonly url: string;
}

declare class URL {
  constructor(input: string, base?: string | URL);
  readonly href: string;
  readonly origin: string;
  readonly protocol: string;
  readonly username: string;
  readonly password: string;
  readonly hostname: string;
  readonly pathname: string;
}

declare function setImmediate(callback: () => void): unknown;
declare function setTimeout(callback: () => void, ms?: number): unknown;

declare const process: {
  argv: string[];
  exitCode?: number | string;
  stdout: { write(text: string): boolean };
  stderr: { write(text: string): boolean };
  cwd(): string;
  on(event: "unhandledRejection", listener: (reason: unknown) => void): void;
  off(event: "unhandledRejection", listener: (reason: unknown) => void): void;
};

declare module "node:fs" {
  export const constants: { O_RDONLY: number; O_NOFOLLOW: number; O_NONBLOCK: number };
  export interface FileStats {
    size: number;
    nlink: number;
    dev: number;
    ino: number;
    mtimeMs: number;
    ctimeMs: number;
    mode: number;
    isSymbolicLink(): boolean;
    isDirectory(): boolean;
    isFile(): boolean;
  }
  export function readdirSync(path: string): string[];
  export function opendirSync(path: string): { readSync(): { name: string } | null; closeSync(): void };
  export function openSync(path: string, flags: number): number;
  export function closeSync(fd: number): void;
  export function fstatSync(fd: number): FileStats;
  export function readSync(fd: number, buffer: Uint8Array, offset: number, length: number, position: number | null): number;
  export function renameSync(oldPath: string, newPath: string): void;
  export function linkSync(existingPath: string, newPath: string): void;
  export function symlinkSync(target: string, path: string): void;
  export function lstatSync(path: string): FileStats;
  export function realpathSync(path: string): string;
  export function chmodSync(path: string, mode: number): void;
  export function readFileSync(path: string | URL, encoding: "utf8"): string;
  export function readFileSync(path: string | URL): Buffer;
  export function writeFileSync(path: string | URL, data: string | Uint8Array, options?: { mode?: number }): void;
  export function mkdirSync(path: string, options?: { recursive?: boolean }): string | undefined;
  export function mkdtempSync(prefix: string): string;
  export function rmSync(path: string, options?: { recursive?: boolean; force?: boolean }): void;
  export function existsSync(path: string): boolean;
}

declare class TextDecoder {
  constructor(label?: string, options?: { fatal?: boolean; ignoreBOM?: boolean });
  decode(input?: Uint8Array): string;
}

declare module "node:path" {
  export function join(...paths: string[]): string;
  export function resolve(...paths: string[]): string;
  export function relative(from: string, to: string): string;
  export function dirname(path: string): string;
  export function basename(path: string): string;
  export function isAbsolute(path: string): boolean;
}

declare module "node:os" {
  export function tmpdir(): string;
}

declare module "node:url" {
  export function fileURLToPath(url: string | URL): string;
}

declare module "node:vm" {
  export class Script {
    constructor(code: string, options?: { filename?: string });
    runInContext(context: object, options?: { timeout?: number }): unknown;
  }
  export function createContext<T extends object>(sandbox: T): T;
}

declare module "node:zlib" {
  export function deflateRawSync(data: Uint8Array, options?: { level?: number }): Buffer;
  export function inflateRawSync(data: Uint8Array): Buffer;
}
