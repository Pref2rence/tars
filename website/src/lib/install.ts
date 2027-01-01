export type InstallPlatform = 'unix' | 'windows';

export interface InstallCommand {
  id: InstallPlatform;
  label: string;
  tabLabel: string;
  prompt: string;
  command: string;
  shellLabel: string;
  copyAriaLabel: string;
  copiedMessage: string;
}

export const INSTALL_COMMANDS: Record<InstallPlatform, InstallCommand> = {
  unix: {
    id: 'unix',
    label: 'macOS / Linux',
    tabLabel: 'macOS / Linux',
    prompt: '$',
    command: 'curl -fsSL https://tars.inceptae.com/install.sh | sh',
    shellLabel: 'sh',
    copyAriaLabel: 'Copy TARS macOS and Linux install command',
    copiedMessage: 'Install command copied',
  },
  windows: {
    id: 'windows',
    label: 'Windows',
    tabLabel: 'Windows (PowerShell)',
    prompt: 'PS>',
    command: 'irm https://tars.inceptae.com/install.ps1 | iex',
    shellLabel: 'PowerShell',
    copyAriaLabel: 'Copy TARS Windows PowerShell install command',
    copiedMessage: 'PowerShell command copied',
  },
};

export const INSTALL_PLATFORM_ORDER: InstallPlatform[] = ['unix', 'windows'];

export const INSTALL_PLATFORM_EVENT = 'tars-install-platform-change';

/** Detect whether the visitor is on Windows using client platform hints. */
export function detectInstallPlatform(): InstallPlatform {
  if (typeof navigator === 'undefined') return 'unix';
  const nav = navigator as Navigator & { userAgentData?: { platform?: string } };
  const uaDataPlatform = nav.userAgentData?.platform;
  if (uaDataPlatform) {
    return /^windows/i.test(uaDataPlatform) ? 'windows' : 'unix';
  }
  return /\bwindows\b/i.test(navigator.userAgent) ? 'windows' : 'unix';
}

export function isInstallPlatform(value: string | null | undefined): value is InstallPlatform {
  return value === 'unix' || value === 'windows';
}
