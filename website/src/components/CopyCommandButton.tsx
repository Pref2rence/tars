import * as React from 'react';
import {
  INSTALL_COMMANDS,
  INSTALL_PLATFORM_EVENT,
  INSTALL_PLATFORM_ORDER,
  detectInstallPlatform,
  isInstallPlatform,
  type InstallPlatform,
} from '@/lib/install';

export default function CopyCommandButton() {
  const [platform, setPlatform] = React.useState<InstallPlatform>('unix');
  const [copied, setCopied] = React.useState(false);
  const timerRef = React.useRef<number | null>(null);

  React.useEffect(() => {
    setPlatform(detectInstallPlatform());

    const onPlatformChange = (event: Event) => {
      const next = (event as CustomEvent<unknown>).detail;
      if (typeof next === 'string' && isInstallPlatform(next)) {
        setPlatform(next);
        setCopied(false);
      }
    };

    window.addEventListener(INSTALL_PLATFORM_EVENT, onPlatformChange);
    return () => {
      window.removeEventListener(INSTALL_PLATFORM_EVENT, onPlatformChange);
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    };
  }, []);

  const active = INSTALL_COMMANDS[platform];

  const handleSelectPlatform = (next: InstallPlatform) => {
    if (next === platform) return;
    setPlatform(next);
    setCopied(false);
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
      timerRef.current = null;
    }
    window.dispatchEvent(new CustomEvent<InstallPlatform>(INSTALL_PLATFORM_EVENT, { detail: next }));
  };

  const handleCopy = () => {
    navigator.clipboard?.writeText(active.command).catch(() => {});
    setCopied(true);
    if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    timerRef.current = window.setTimeout(() => setCopied(false), 1800);
  };

  return (
    <div className="flex max-w-full flex-col items-center gap-2.5">
      <button
        type="button"
        onClick={handleCopy}
        className="cmd-pill max-w-full"
        title={active.command}
        aria-label={active.copyAriaLabel}
      >
        <span className="overflow-x-auto whitespace-nowrap">
          <span className="mr-1.5 text-[var(--color-cmd-arrow)] select-none">{active.prompt}</span>
          {active.command}
        </span>
        <span className="shrink-0 font-bold text-[var(--color-cmd-arrow)]" aria-hidden="true">
          {copied ? '✓' : '→'}
        </span>
      </button>

      <div
        className="cmd-platform-switch"
        role="tablist"
        aria-label="Select operating system install command"
      >
        {INSTALL_PLATFORM_ORDER.map((id, idx) => {
          const item = INSTALL_COMMANDS[id];
          const isActive = id === platform;
          return (
            <React.Fragment key={id}>
              {idx > 0 && (
                <span className="select-none text-[var(--color-text-muted)] opacity-45" aria-hidden="true">
                  ·
                </span>
              )}
              <button
                type="button"
                role="tab"
                aria-selected={isActive}
                onClick={() => handleSelectPlatform(id)}
                className={`cmd-platform-tab ${isActive ? 'is-active' : ''}`}
              >
                {item.tabLabel}
              </button>
            </React.Fragment>
          );
        })}
      </div>

      <div
        role="status"
        aria-live="polite"
        className={`tars-toast ${copied ? 'show' : ''}`}
      >
        {active.copiedMessage}
      </div>
    </div>
  );
}
