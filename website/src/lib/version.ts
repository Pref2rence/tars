declare const __TARS_VERSION__: string;

/** Latest stable release version (from git tags, falling back to `Cargo.toml`). */
export const tarsVersion = __TARS_VERSION__;

/** Display label used in the site chrome, e.g. `v0.3.8`. */
export const tarsVersionLabel = `v${tarsVersion}`;
