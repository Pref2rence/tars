import * as React from 'react';

interface QuickStep {
  step: string;
  title: string;
  command: string;
  note: string;
}

const QUICK_STEPS: QuickStep[] = [
  {
    step: '01 · INSTALL',
    title: 'Fetch prebuilt binary (verifies SHA256SUMS.txt)',
    command: 'curl -fsSL https://raw.githubusercontent.com/Pref2rence/tars/v0.3.0/install.sh | sh',
    note: 'Installs into ~/.local/bin without editing shell rc files. Or build from source with cargo build --locked --profile dist --bin tars.',
  },
  {
    step: '02 · AUTHENTICATE',
    title: 'Save a provider key in isolated 0600 storage',
    command: 'tars auth set openai-responses',
    note: 'TARS never implicitly reads ambient shell keys. Pass --api-key-env <VAR> in CI or headless pipelines.',
  },
  {
    step: '03 · LAUNCH',
    title: 'Start the TUI or run a headless prompt',
    command: 'tars -p --profile fast "Summarize this repository"',
    note: 'Run tars with no flags for the interactive TUI, tars -c to continue, or tars -r to pick a saved session.',
  },
];

interface PlatformRow {
  target: string;
  arch: string;
  runtimeStatus: string;
  fileTools: string;
  sandbox: string;
  verified: boolean;
}

const PLATFORM_MATRIX: PlatformRow[] = [
  {
    target: 'macOS',
    arch: 'aarch64 / x86_64',
    runtimeStatus: 'Verified in CI',
    fileTools: 'Supported',
    sandbox: 'Seatbelt',
    verified: true,
  },
  {
    target: 'Linux',
    arch: 'x86_64 / aarch64 (glibc >= 2.35)',
    runtimeStatus: 'Verified in CI',
    fileTools: 'Supported',
    sandbox: 'bwrap + seccomp-BPF (needs userns)',
    verified: true,
  },
  {
    target: 'Windows',
    arch: 'Native build',
    runtimeStatus: 'Unverified (not in CI)',
    fileTools: 'Not yet implemented',
    sandbox: 'Fail-closed (no backend yet)',
    verified: false,
  },
];

export default function QuickStartSection() {
  const [copiedIndex, setCopiedIndex] = React.useState<number | null>(null);
  const timerRef = React.useRef<number | null>(null);

  React.useEffect(() => {
    return () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    };
  }, []);

  const handleCopy = (command: string, index: number) => {
    navigator.clipboard?.writeText(command).catch(() => {});
    setCopiedIndex(index);
    if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    timerRef.current = window.setTimeout(() => setCopiedIndex(null), 1800);
  };

  return (
    <section className="page-section" id="quickstart">
      <div className="section-rule">
        <span>◇ &nbsp; QUICK START &amp; PLATFORM STATUS</span>
        <span className="section-rule-dots" aria-hidden="true" />
        <span>V0.3.0 · MIT LICENSE</span>
      </div>

      <div className="mb-9 flex flex-wrap items-end justify-between gap-6">
        <h2 className="section-title">
          Up and running in <span className="serif-accent text-[1.14em]">three</span> commands.
        </h2>
        <span className="font-mono text-[11px] tracking-[0.06em] text-[var(--color-text-muted)]">
          PREBUILT BINARIES OR RUST 1.96+ SOURCE BUILD
        </span>
      </div>

      <div className="grid grid-cols-1 gap-5 lg:grid-cols-[1.05fr_0.95fr]">
        {/* Left: 3 Copyable Setup Steps */}
        <div className="flex flex-col gap-4">
          {QUICK_STEPS.map((item, index) => {
            const isCopied = copiedIndex === index;
            return (
              <article key={item.step} className="inset-card flex flex-col gap-3 p-6">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="font-mono text-[11px] font-semibold tracking-[0.06em] text-[var(--color-accent-signal)]">
                    {item.step}
                  </span>
                  <span className="text-[13px] font-medium text-[var(--color-text-secondary)]">
                    {item.title}
                  </span>
                </div>

                <div className="flex items-center justify-between gap-3 rounded-[10px] bg-[var(--color-bg-stage)] px-3.5 py-2.5 text-[#efeae0] shadow-[inset_0_0_0_1px_var(--color-border-stage)]">
                  <code className="overflow-x-auto font-mono text-[12px] whitespace-nowrap text-[#efeae0]">
                    $ {item.command}
                  </code>
                  <button
                    type="button"
                    onClick={() => handleCopy(item.command, index)}
                    className="shrink-0 cursor-pointer rounded-[6px] bg-[#232320] px-2.5 py-1 font-mono text-[10.5px] font-medium text-[#d2c8b5] shadow-[inset_0_0_0_1px_rgba(239,234,224,0.1)] transition-colors duration-180 hover:text-[#f06428]"
                    aria-label={`Copy ${item.step} command`}
                  >
                    {isCopied ? 'Copied ✓' : 'Copy'}
                  </button>
                </div>

                <p className="text-[12.5px] leading-[1.55] text-[var(--color-text-muted)]">
                  {item.note}
                </p>
              </article>
            );
          })}
        </div>

        {/* Right: Honest Platform Support Matrix */}
        <article className="bench-panel justify-between">
          <span className="bench-corner bench-corner--tl" aria-hidden="true" />
          <span className="bench-corner bench-corner--tr" aria-hidden="true" />
          <span className="bench-corner bench-corner--bl" aria-hidden="true" />
          <span className="bench-corner bench-corner--br" aria-hidden="true" />

          <div>
            <div className="flex flex-wrap items-center justify-between gap-3 border-b border-dashed border-[var(--color-border-inset)] pb-4">
              <div>
                <div className="font-mono text-[10px] tracking-[0.1em] text-[var(--color-text-muted)] uppercase">
                  FIG 05 · Platform Support &amp; CI Ledger
                </div>
                <h3 className="mt-1.5 text-[20px] font-semibold tracking-[-0.022em]">
                  Verified where CI tests real sandboxes
                </h3>
              </div>
              <span className="font-mono text-[10.5px] text-[var(--color-text-muted)]">
                README.MD · HONEST STATUS
              </span>
            </div>

            <div className="mt-5 flex flex-col gap-3">
              {PLATFORM_MATRIX.map((row) => (
                <div
                  key={row.target}
                  className="rounded-[12px] bg-[var(--color-bg-canvas)] p-4 shadow-[inset_0_0_0_1px_var(--color-border-inset)]"
                >
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex items-baseline gap-2.5">
                      <span className="text-[16px] font-semibold tracking-[-0.015em]">
                        {row.target}
                      </span>
                      <span className="font-mono text-[10.5px] text-[var(--color-text-muted)]">
                        {row.arch}
                      </span>
                    </div>
                    <span
                      className={`rounded-full px-2.5 py-0.5 font-mono text-[10px] font-medium ${
                        row.verified
                          ? 'bg-[var(--color-accent-signal)] text-[var(--color-ink-on-accent)]'
                          : 'bg-[var(--color-bg-pill)] text-[var(--color-text-muted)]'
                      }`}
                    >
                      {row.runtimeStatus}
                    </span>
                  </div>

                  <div className="mt-3 grid grid-cols-1 gap-2 border-t border-[var(--color-border-inset)] pt-2.5 font-mono text-[11px] sm:grid-cols-2">
                    <div>
                      <span className="text-[var(--color-text-muted)]">File tools: </span>
                      <span className="text-[var(--color-text-primary)]">{row.fileTools}</span>
                    </div>
                    <div>
                      <span className="text-[var(--color-text-muted)]">Sandbox: </span>
                      <span className="text-[var(--color-text-primary)]">{row.sandbox}</span>
                    </div>
                  </div>
                </div>
              ))}
            </div>

            <p className="mt-4 text-[12px] leading-[1.55] text-[var(--color-text-muted)]">
              macOS binaries are not yet Apple Developer ID signed or notarized; manual SHA-256 and{' '}
              <code>gh attestation verify</code> receipts ship with every release.
            </p>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-3 border-t border-[var(--color-border-inset)] pt-4 font-mono text-[11px]">
            <div className="flex flex-wrap gap-4">
              <a
                href="https://github.com/Pref2rence/tars"
                target="_blank"
                rel="noopener noreferrer"
                className="text-[var(--color-text-primary)] underline decoration-[var(--color-border-default)] underline-offset-4 transition-colors hover:text-[var(--color-accent-signal)]"
              >
                GitHub Repo ↗
              </a>
              <a
                href="https://github.com/Pref2rence/tars-bench"
                target="_blank"
                rel="noopener noreferrer"
                className="text-[var(--color-text-primary)] underline decoration-[var(--color-border-default)] underline-offset-4 transition-colors hover:text-[var(--color-accent-signal)]"
              >
                tars-bench ↗
              </a>
              <a
                href="/design-system"
                className="text-[var(--color-text-primary)] underline decoration-[var(--color-border-default)] underline-offset-4 transition-colors hover:text-[var(--color-accent-signal)]"
              >
                Design System →
              </a>
            </div>
          </div>
        </article>
      </div>
    </section>
  );
}
