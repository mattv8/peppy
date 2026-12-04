#!/usr/bin/env node
// Entry point for the peppy-plugin CLI. Run `pnpm build` first (prepack does this on pack).
import { runCli } from "../dist/cli.js";

process.exitCode = runCli(process.argv.slice(2));
