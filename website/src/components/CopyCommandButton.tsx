import * as React from 'react';

const INSTALL_CMD =
  'curl -fsSL https://raw.githubusercontent.com/Pref2rence/tars/v0.3.1/install.sh | sh';

export default function CopyCommandButton() {
  const [copied, setCopied] = React.useState(false);
  const timerRef = React.useRef<number | null>(null);

  React.useEffect(() => {
    return () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    };
  }, []);

  const handleCopy = () => {
    navigator.clipboard?.writeText(INSTALL_CMD).catch(() => {});
    setCopied(true);
    if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    timerRef.current = window.setTimeout(() => setCopied(false), 1800);
  };

  return (
    <>
      <button
        type="button"
        onClick={handleCopy}
        className="cmd-pill"
        title={INSTALL_CMD}
        aria-label="Copy TARS install command"
      >
        <span>$ curl -fsSL .../tars/v0.3.1/install.sh | sh</span>
        <span className="font-bold text-[var(--color-cmd-arrow)]" aria-hidden="true">
          {copied ? '✓' : '→'}
        </span>
      </button>

      <div
        role="status"
        aria-live="polite"
        className={`tars-toast ${copied ? 'show' : ''}`}
      >
        Install command copied
      </div>
    </>
  );
}
