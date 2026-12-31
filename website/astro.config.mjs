// @ts-check
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { defineConfig } from 'astro/config';
import react from '@astrojs/react';
import tailwindcss from '@tailwindcss/vite';

const STABLE_TAG_RE = /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;

/**
 * Compare two numeric [major, minor, patch] tuples in descending order.
 * @param {[number, number, number]} a
 * @param {[number, number, number]} b
 */
function compareSemverDesc(a, b) {
  return b[0] - a[0] || b[1] - a[1] || b[2] - a[2];
}

function readLatestStableTagVersion() {
  try {
    const output = execFileSync('git', ['tag', '--list', 'v*'], {
      cwd: new URL('..', import.meta.url),
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    });
    /** @type {Array<[number, number, number]>} */
    const stable = [];
    for (const raw of output.split(/\r?\n/)) {
      const match = raw.trim().match(STABLE_TAG_RE);
      if (match) {
        stable.push([Number(match[1]), Number(match[2]), Number(match[3])]);
      }
    }
    if (stable.length === 0) {
      return null;
    }
    stable.sort(compareSemverDesc);
    const [major, minor, patch] = stable[0];
    return `${major}.${minor}.${patch}`;
  } catch {
    return null;
  }
}

function readCargoVersion() {
  const cargoToml = readFileSync(new URL('../Cargo.toml', import.meta.url), 'utf8');
  const workspacePackage = cargoToml.split('[workspace.package]')[1];
  if (!workspacePackage) {
    throw new Error('Cargo.toml is missing [workspace.package]');
  }
  const section = workspacePackage.split(/\n\[/)[0];
  const match = section.match(/^\s*version\s*=\s*"([^"]+)"/m);
  if (!match) {
    throw new Error('Cargo.toml [workspace.package] is missing version');
  }
  return match[1];
}

function readTarsVersion() {
  const override = process.env.TARS_VERSION?.trim();
  if (override) {
    return override.replace(/^v/, '');
  }
  return readLatestStableTagVersion() ?? readCargoVersion();
}

const tarsVersion = readTarsVersion();

export default defineConfig({
  integrations: [react()],
  vite: {
    plugins: [tailwindcss()],
    define: {
      __TARS_VERSION__: JSON.stringify(tarsVersion),
    },
  },
});
