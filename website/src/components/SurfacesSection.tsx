import * as React from 'react';
import { tarsVersion, tarsVersionLabel } from '@/lib/version';

type SurfaceId = 'tui' | 'cli';

const SPINNER_FRAMES = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

const TABS: Array<{ id: SurfaceId; label: string }> = [
  { id: 'tui', label: 'Interactive TUI' },
  { id: 'cli', label: 'Headless CLI' },
];

export default function SurfacesSection() {
  const stageRef = React.useRef<HTMLDivElement | null>(null);
  const timersRef = React.useRef<number[]>([]);

  const [activeId, setActiveId] = React.useState<SurfaceId>('tui');
  const [inView, setInView] = React.useState(false);
  const [step, setStep] = React.useState(0);
  const [spinnerIdx, setSpinnerIdx] = React.useState(0);

  const clearTimers = React.useCallback(() => {
    timersRef.current.forEach((id) => window.clearTimeout(id));
    timersRef.current = [];
  }, []);

  const playSequence = React.useCallback(
    (surface: SurfaceId) => {
      clearTimers();

      const reducedMotion =
        typeof window !== 'undefined' &&
        window.matchMedia('(prefers-reduced-motion: reduce)').matches;

      if (reducedMotion) {
        setStep(surface === 'tui' ? 8 : 7);
        return;
      }

      setStep(0);
      const schedule: Array<[number, number]> =
        surface === 'tui'
          ? [
              [1, 140],
              [2, 750],
              [3, 1450],
              [4, 2250],
              [5, 2950],
              [6, 3700],
              [7, 4550],
              [8, 5400],
            ]
          : [
              [1, 140],
              [2, 700],
              [3, 1300],
              [4, 1950],
              [5, 2600],
              [6, 3300],
              [7, 3950],
            ];

      schedule.forEach(([targetStep, delay]) => {
        timersRef.current.push(
          window.setTimeout(() => {
            setStep(targetStep);
          }, delay),
        );
      });
    },
    [clearTimers],
  );

  React.useEffect(() => {
    const el = stageRef.current;
    if (!el) return;

    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setInView(true);
          observer.disconnect();
        }
      },
      { threshold: 0.22 },
    );

    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  React.useEffect(() => {
    if (!inView) return;
    playSequence(activeId);
    return clearTimers;
  }, [inView, activeId, playSequence, clearTimers]);

  const tuiRunning = activeId === 'tui' && step >= 1 && step < 8;
  React.useEffect(() => {
    if (!tuiRunning) return;
    const id = window.setInterval(() => {
      setSpinnerIdx((i) => (i + 1) % SPINNER_FRAMES.length);
    }, 95);
    return () => window.clearInterval(id);
  }, [tuiRunning]);

  const handleSelectTab = (id: SurfaceId) => {
    setActiveId(id);
    if (!inView) setInView(true);
  };

  return (
    <section className="page-section" id="surfaces">
      <div className="section-rule">
        <span>◇ &nbsp; TWO SURFACES, ONE BINARY</span>
        <span className="section-rule-dots" aria-hidden="true" />
        <span>INTERACTIVE TUI · HEADLESS CLI</span>
      </div>

      <div className="mb-9 flex flex-wrap items-end justify-between gap-6">
        <h2 className="section-title">
          One binary. <span className="serif-accent text-[1.14em]">Interactive</span> or headless.
        </h2>

        <div className="flex flex-wrap items-center gap-2.5">
          <div
            role="tablist"
            aria-label="TARS execution surfaces"
            className="inline-flex flex-wrap gap-1.5 rounded-full bg-[var(--color-bg-surface)] p-1.5 shadow-[inset_0_0_0_1px_var(--color-border-inset)]"
          >
            {TABS.map((tab) => {
              const isSelected = tab.id === activeId;
              return (
                <button
                  key={tab.id}
                  type="button"
                  role="tab"
                  aria-selected={isSelected}
                  onClick={() => handleSelectTab(tab.id)}
                  className={`cursor-pointer rounded-full px-3.5 py-1.5 font-mono text-[11px] font-medium transition-all duration-180 ${
                    isSelected
                      ? 'bg-[var(--color-accent-signal)] text-[var(--color-ink-on-accent)]'
                      : 'text-[var(--color-text-secondary)] hover:text-[var(--color-text-primary)]'
                  }`}
                >
                  {tab.label}
                </button>
              );
            })}
          </div>

          <button
            type="button"
            onClick={() => playSequence(activeId)}
            title="Replay terminal demo"
            className="cursor-pointer rounded-full bg-[var(--color-bg-surface)] px-[11px] py-[7px] font-mono text-[10.5px] text-[var(--color-text-muted)] shadow-[inset_0_0_0_1px_var(--color-border-inset)] transition-all duration-180 hover:-translate-y-px hover:text-[var(--color-accent-signal)]"
          >
            ↻ Replay
          </button>
        </div>
      </div>

      {/* Full-Width Warm Charcoal Fixed-Height Animated Terminal Stage (Zero Layout Shift) */}
      <div
        ref={stageRef}
        className="stage-surface flex min-h-[560px] flex-col p-6 sm:p-8 lg:h-[556px]"
        role="tabpanel"
      >
        {activeId === 'tui' && (
          <div className="relative z-10 flex flex-1 flex-col justify-between font-mono text-[12px] leading-[1.58]">
            <div>
              {/* 1. Authentic TARS Header Line */}
              <div className="flex flex-wrap items-center justify-between gap-2 pb-4 text-[12px]">
                <div>
                  <span className="font-bold text-[#f06428]">TARS</span>
                  <span className="text-[#8c867b]"> {tarsVersionLabel}</span>
                  <span className="text-[#6e6a61]"> · </span>
                  <span className="text-[#efeae0]">
                    Fix expired refresh race in @src/auth/token.rs
                  </span>
                </div>
                <span className="hidden text-[11px] text-[#7a756b] sm:inline">
                  ~/acme-api · OSC 11 dark
                </span>
              </div>

              {/* 2. Authentic Single-Column Transcript: Sub-Agents + Diff + Wakeups */}
              <div className="flex flex-col gap-2.5">
                <div
                  className={`flex items-start gap-2 pl-1 text-[#efeae0] transition-all duration-300 ${
                    step >= 1 ? 'translate-y-0 opacity-100' : 'translate-y-1.5 opacity-0'
                  }`}
                >
                  <span className="font-bold text-[#f06428] select-none">›</span>
                  <span>
                    Fix expired refresh race in{' '}
                    <span className="text-[#f06428]">@src/auth/token.rs</span> and add regression
                    tests
                  </span>
                </div>

                <div
                  className={`space-y-0.5 text-[11.5px] transition-all duration-300 ${
                    step >= 2 ? 'translate-y-0 opacity-100' : 'translate-y-1.5 opacity-0'
                  }`}
                >
                  <div className="text-[#d2c8b5]">
                    <span className="mr-1.5 text-[#f06428]">◆</span>
                    Used 2 tools{' '}
                    <span className="text-[#8c867b]">
                      (spawn_agent · explore ×2 · read-only · child &lt;= parent)
                    </span>
                  </div>
                  {step >= 6 && <div className="text-[#7a756b]">─ Worked for 1.4s ─</div>}
                </div>

                <div className="space-y-1.5 text-[11.5px]">
                  <div
                    className={`transition-all duration-300 ${
                      step >= 4 ? 'translate-y-0 opacity-100' : 'translate-y-1.5 opacity-0'
                    }`}
                  >
                    <div className="text-[#a6a094]">
                      <span className="mr-1.5 text-[#98d8a6]">●</span>
                      Task notification · explore (completed) · op 01a25490…
                    </div>
                    <div className="pl-4 text-[#d8d3c8]">
                      Found token expiry check at src/auth/token.rs:43 without leeway.
                    </div>
                  </div>

                  <div
                    className={`transition-all duration-300 ${
                      step >= 5 ? 'translate-y-0 opacity-100' : 'translate-y-1.5 opacity-0'
                    }`}
                  >
                    <div className="text-[#a6a094]">
                      <span className="mr-1.5 text-[#98d8a6]">●</span>
                      Task notification · explore (completed) · op 01a25491…
                    </div>
                    <div className="pl-4 text-[#d8d3c8]">
                      auth::refresh tests do not cover concurrent near-expiry refresh.
                    </div>
                  </div>
                </div>

                {/* Inline Patch & Sandboxed Verification */}
                <div
                  className={`border-l border-[rgba(239,234,224,0.16)] pl-3.5 text-[11.5px] transition-all duration-300 ${
                    step >= 6 ? 'translate-y-0 opacity-100' : 'translate-y-1.5 opacity-0'
                  }`}
                >
                  <div className="flex flex-wrap items-center gap-x-3 text-[#a6a094]">
                    <span className="text-[#d2c8b5]">● edit_file</span>
                    <span>src/auth/token.rs</span>
                    <span className="text-[#98d8a6]">+12 -4</span>
                  </div>
                  <div className="mt-1 space-y-0.5 text-[11px]">
                    <div className="bg-[rgba(240,100,40,0.12)] px-1.5 text-[#f4936a]">
                      - 43   if token.expires_at &lt;= now {'{'}
                    </div>
                    <div className="bg-[rgba(134,201,149,0.12)] px-1.5 text-[#98d8a6]">
                      + 43   if token.expires_at &lt;= now + REFRESH_LEEWAY {'{'}
                    </div>
                  </div>
                </div>

                <div
                  className={`text-[11.5px] text-[#efeae0] transition-all duration-300 ${
                    step >= 7 ? 'translate-y-0 opacity-100' : 'translate-y-1.5 opacity-0'
                  }`}
                >
                  <span className="mr-2 text-[#98d8a6]">✓</span>
                  Added 30s refresh leeway and verified{' '}
                  <span className="text-[#98d8a6]">cargo test auth::refresh</span> (4 passed ·
                  sandboxed).
                </div>
              </div>
            </div>

            {/* Bottom Chrome: Activity Bar + Authentic Embedded-Pill Composer + Footer & Queue */}
            <div className="pt-4">
              {/* Activity Line */}
              <div className="flex flex-wrap items-center justify-between gap-2 text-[11.5px] text-[#a6a094]">
                {tuiRunning ? (
                  <span>
                    <span className="mr-1.5 text-[#f06428]">{SPINNER_FRAMES[spinnerIdx]}</span>
                    {step < 4
                      ? 'Running · 2 sub-agents active · 1 bg shell (Ctrl-B)'
                      : step < 7
                        ? 'Generating · 1.2s · 1 bg shell (Ctrl-B)'
                        : 'Running queued follow-up · docs/auth.md'}
                  </span>
                ) : (
                  <span className="text-[#7a756b]">
                    /agents inspect children · /diff &amp; /rewind checkpoints · Ctrl-R history
                  </span>
                )}
                <span className="text-[11px] text-[#7a756b]">
                  {tuiRunning ? 'Esc interrupts · never quits' : 'OSC 52 auto-copy'}
                </span>
              </div>

              {/* Authentic TARS Rounded Composer with Accent Border & Embedded Status Pill */}
              <div className="relative mt-2 rounded-[8px] border border-[rgba(240,100,40,0.78)] px-3.5 pt-2.5 pb-3.5">
                <div className="flex items-center gap-2 text-[12px]">
                  <span className="font-bold text-[#f06428] select-none">❯</span>
                  <span className="text-[#f06428]">▏</span>
                  <span className="text-[#7a756b]">
                    {step === 3
                      ? 'Update docs/auth.md with the 30s leeway'
                      : 'Ask something… (@ files · / commands · ! shell · paste image)'}
                  </span>
                </div>
                <span className="absolute right-3 -bottom-[9px] bg-[#1c1c1a] px-2 text-[11px] text-[#a6a094]">
                  workspace-access · claude-sonnet-4
                </span>
              </div>

              {/* Authentic Footer Status Line */}
              <div className="mt-3 flex flex-wrap items-center justify-between gap-2 text-[11px] text-[#8c867b]">
                <span>/command · @ file/directory · Shift-Tab mode</span>
                <span>
                  {tuiRunning ? (
                    <>
                      <span className="text-[#f06428]">Running</span> · ctx 14% / 200k
                    </>
                  ) : (
                    <span className="text-[#d2c8b5]">
                      Completed (background wakeup) · ctx 14% / 200k
                    </span>
                  )}
                </span>
              </div>

              {/* Authentic Queue Bar */}
              <div className="mt-1 min-h-[20px] text-[11px]">
                {step >= 3 && step < 8 ? (
                  <div className="transition-opacity duration-250">
                    <span className="font-semibold text-[#f06428]">Queued (1): </span>
                    <span className="text-[#d2c8b5]">
                      Update docs/auth.md with the 30s leeway
                    </span>
                    <span className="text-[#7a756b]"> · /queue</span>
                  </div>
                ) : step >= 8 ? (
                  <div className="text-[#98d8a6] transition-opacity duration-250">
                    ✓ Queued follow-up completed · docs/auth.md updated
                  </div>
                ) : null}
              </div>
            </div>
          </div>
        )}

        {activeId === 'cli' && (
          <div className="relative z-10 flex flex-1 flex-col justify-between font-mono text-[12px] leading-[1.62]">
            <div className="flex flex-col gap-3.5">
              <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[rgba(239,234,224,0.08)] pb-3 text-[11px] text-[#8c867b]">
                <span>zsh — ~/acme-api</span>
                <span>HEADLESS · NON-INTERACTIVE CI</span>
              </div>

              <div
                className={`text-[#efeae0] transition-all duration-300 ${
                  step >= 1 ? 'translate-y-0 opacity-100' : 'translate-y-1.5 opacity-0'
                }`}
              >
                <span className="mr-2 font-bold text-[#f06428] select-none">$</span>
                <span>
                  git diff origin/main | tars -p --profile fast --api-key-env OPENAI_API_KEY
                  --output-format stream-json &quot;Audit token expiry&quot;
                </span>
              </div>

              <div className="space-y-1.5 pl-3 text-[11.5px] break-all">
                <div
                  className={`text-[#8c867b] transition-all duration-300 ${
                    step >= 2 ? 'translate-y-0 opacity-100' : 'translate-y-1.5 opacity-0'
                  }`}
                >
                  {
                    '{"type":"model_started","conversation_id":"01a25490-8480-76b5","invocation_id":{"round_id":0}}'
                  }
                </div>
                <div
                  className={`text-[#a6a094] transition-all duration-300 ${
                    step >= 3 ? 'translate-y-0 opacity-100' : 'translate-y-1.5 opacity-0'
                  }`}
                >
                  {
                    '{"type":"tool_call","name":"read_file","arguments":{"path":"src/auth/token.rs"}}'
                  }
                </div>
                <div
                  className={`text-[#efeae0] transition-all duration-300 ${
                    step >= 4 ? 'translate-y-0 opacity-100' : 'translate-y-1.5 opacity-0'
                  }`}
                >
                  {
                    '{"type":"text_delta","delta":"Found token expiry check at src/auth/token.rs:43 without leeway.","truncated":false}'
                  }
                </div>
                <div
                  className={`text-[#98d8a6] transition-all duration-300 ${
                    step >= 5 ? 'translate-y-0 opacity-100' : 'translate-y-1.5 opacity-0'
                  }`}
                >
                  {
                    '{"type":"result","kind":"completed","status":"completed","usage":{"cache_read_tokens":1920,"cache_hit_rate":0.77,"model_rounds":1}}'
                  }
                </div>
              </div>

              <div
                className={`mt-2 border-t border-[rgba(239,234,224,0.08)] pt-4 text-[#efeae0] transition-all duration-300 ${
                  step >= 6 ? 'translate-y-0 opacity-100' : 'translate-y-1.5 opacity-0'
                }`}
              >
                <span className="mr-2 font-bold text-[#f06428] select-none">$</span>
                <span>tars doctor --json</span>
              </div>

              <div
                className={`space-y-1 pl-3 text-[11.5px] text-[#98d8a6] break-all transition-all duration-300 ${
                  step >= 7 ? 'translate-y-0 opacity-100' : 'translate-y-1.5 opacity-0'
                }`}
              >
                <div>
                  {
                    `{"fail":0,"items":[{"category":"runtime","label":"TARS","detail":"version ${tarsVersion} (macos/aarch64)","status":"ok"},`
                  }
                </div>
                <div>
                  {
                    ' {"category":"sandbox","label":"OS Sandbox","status":"ok"},{"category":"tools","label":"ripgrep","detail":"14.1.1 (sha256 verified)","status":"ok"}]}'
                  }
                </div>
              </div>
            </div>

            <div className="mt-4 flex flex-wrap items-center justify-between gap-2 border-t border-[rgba(239,234,224,0.08)] pt-3 text-[11px] text-[#8c867b]">
              <span>Exit codes: 0 complete · 1 error · 2 args · 124 deadline · 130 cancelled</span>
              <span className="text-[#d2c8b5]">
                Piped stdin auto-disables interactive prompts · 0 network calls in doctor
              </span>
            </div>
          </div>
        )}
      </div>
    </section>
  );
}
