// @ts-check
import { readFileSync } from 'node:fs';
import { defineConfig } from 'astro/config';
import react from '@astrojs/react';
import tailwindcss from '@tailwindcss/vite';

function readTarsVersion() {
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
