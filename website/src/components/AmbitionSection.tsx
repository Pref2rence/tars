import * as React from 'react';

interface BenchmarkBar {
  label: string;
  valueLabel: string;
  targetWidth: string;
  delayMs: number;
  isTars?: boolean;
}

const MEMORY_BARS: BenchmarkBar[] = [
  { label: 'TARS 0.2.1', valueLabel: '13.7 MiB', targetWidth: '2.2%', delayMs: 0, isTars: true },
  { label: 'Pi 1.4.0', valueLabel: '138.6 MiB', targetWidth: '16.7%', delayMs: 90 },
  { label: 'Claude Code', valueLabel: '191.8 MiB', targetWidth: '23.0%', delayMs: 180 },
  { label: 'DSH 0.2.3', valueLabel: '233.2 MiB', targetWidth: '28.0%', delayMs: 270 },
  { label: 'OpenCode', valueLabel: '832.2 MiB', targetWidth: '100%', delayMs: 360 },
];

const STARTUP_BARS: BenchmarkBar[] = [
  { label: 'TARS 0.2.1', valueLabel: '55.6 ms', targetWidth: '2.5%', delayMs: 45, isTars: true },
  { label: 'Claude Code', valueLabel: '160.4 ms', targetWidth: '6.8%', delayMs: 135 },
  { label: 'Pi 1.4.0', valueLabel: '188.7 ms', targetWidth: '8.0%', delayMs: 225 },
  { label: 'DSH 0.2.3', valueLabel: '611.0 ms', targetWidth: '25.8%', delayMs: 315 },
  { label: 'OpenCode', valueLabel: '2,372 ms', targetWidth: '100%', delayMs: 405 },
];

function useCountUp(target: number, active: boolean, runKey: number) {
  const [value, setValue] = React.useState('0.0');

  React.useEffect(() => {
    if (!active) {
      setValue('0.0');
      return;
    }

    const duration = 1150;
    const start = performance.now();
    let rafId = 0;

    const tick = (now: number) => {
      const p = Math.min((now - start) / duration, 1);
      const eased = 1 - Math.pow(1 - p, 3);
      setValue((target * eased).toFixed(1));
      if (p < 1) {
        rafId = window.requestAnimationFrame(tick);
      }
    };

    rafId = window.requestAnimationFrame(tick);
    return () => window.cancelAnimationFrame(rafId);
  }, [target, active, runKey]);

  return value;
}

export default function AmbitionSection() {
  const benchRef = React.useRef<HTMLDivElement | null>(null);
  const cardsRef = React.useRef<HTMLDivElement | null>(null);

  const [benchVisible, setBenchVisible] = React.useState(false);
  const [cardsVisible, setCardsVisible] = React.useState(false);
  const [runKey, setRunKey] = React.useState(0);
  const replayTimerRef = React.useRef<number | null>(null);

  const memCount = useCountUp(13.7, benchVisible, runKey);
  const startupCount = useCountUp(55.6, benchVisible, runKey);

  React.useEffect(() => {
    const observer = new IntersectionObserver(
      (entries) => {
        entries.forEach((entry) => {
          if (!entry.isIntersecting) return;
          if (entry.target === benchRef.current) {
            setBenchVisible(true);
          }
          if (entry.target === cardsRef.current) {
            setCardsVisible(true);
          }
        });
      },
      { threshold: 0.22 },
    );

    if (benchRef.current) observer.observe(benchRef.current);
    if (cardsRef.current) observer.observe(cardsRef.current);

    return () => {
      observer.disconnect();
      if (replayTimerRef.current !== null) window.clearTimeout(replayTimerRef.current);
    };
  }, []);

  const replayBenchmarks = () => {
    if (replayTimerRef.current !== null) window.clearTimeout(replayTimerRef.current);
    setBenchVisible(false);
    replayTimerRef.current = window.setTimeout(() => {
      setRunKey((k) => k + 1);
      setBenchVisible(true);
    }, 80);
  };

  return (
    <section className="ambition-section" id="ambition">
      <div className="section-rule">
        <span>◇ &nbsp; BENCHMARK BM02 &amp; DEPLOYMENT REACH</span>
        <span className="section-rule-dots" aria-hidden="true" />
        <span>APPLE M3 PRO · MACOS ARM64</span>
      </div>

      <div className="mb-9 flex flex-wrap items-end justify-between gap-6">
        <h2 className="section-title">
          Lighter agent shapes your{' '}
          <span className="serif-accent text-[1.14em]">heavier</span> ambition
        </h2>
        <div className="flex items-center gap-3">
          <span className="font-mono text-[11px] tracking-[0.06em] text-[var(--color-text-muted)]">
            LOWER IS BETTER · TARS-BENCH BM02
          </span>
          <button
            type="button"
            onClick={replayBenchmarks}
            className="cursor-pointer rounded-full bg-[var(--color-bg-surface)] px-[11px] py-[6px] font-mono text-[10.5px] text-[var(--color-text-muted)] shadow-[inset_0_0_0_1px_var(--color-border-inset)] transition-all duration-180 hover:-translate-y-px hover:text-[var(--color-accent-signal)]"
          >
            ↻ Replay
          </button>
        </div>
      </div>

      {/* PART A: EDITORIAL HATCHED INSTRUMENT CHARTS */}
      <div
        ref={benchRef}
        className={`bench-grid mb-14 grid grid-cols-1 gap-5 lg:grid-cols-2 ${benchVisible ? 'is-visible' : ''}`}
      >
        {/* Chart 1: Peak Memory RSS P50 */}
        <article className="bench-panel">
          <span className="bench-corner bench-corner--tl" aria-hidden="true" />
          <span className="bench-corner bench-corner--tr" aria-hidden="true" />
          <span className="bench-corner bench-corner--bl" aria-hidden="true" />
          <span className="bench-corner bench-corner--br" aria-hidden="true" />

          <div className="flex items-end justify-between gap-4 border-b border-dashed border-[var(--color-border-inset)] pb-[18px]">
            <div>
              <div className="font-mono text-[10px] tracking-[0.1em] text-[var(--color-text-muted)] uppercase">
                FIG 01 · Peak Memory (RSS P50)
              </div>
              <div className="mt-2 flex items-baseline gap-2">
                <span className="font-sans text-[clamp(40px,3.8vw,52px)] leading-[0.95] font-medium tracking-[-0.04em] text-[var(--color-text-primary)] tabular-nums">
                  {memCount}
                </span>
                <span className="font-serif text-[24px] italic text-[var(--color-text-secondary)]">
                  MiB
                </span>
              </div>
            </div>
            <div className="flex flex-col items-end gap-0.5 text-right">
              <span className="font-serif text-[28px] leading-none italic text-[var(--color-accent-signal)]">
                {'{14×}'}
              </span>
              <span className="font-mono text-[10px] tracking-[0.06em] text-[var(--color-text-muted)] uppercase">
                lower RAM vs peer
              </span>
            </div>
          </div>

          <div className="flex flex-col gap-[11px]">
            {MEMORY_BARS.map((bar) => (
              <div
                key={bar.label}
                className={`chart-row ${bar.isTars ? 'chart-row--tars' : ''}`}
                style={
                  {
                    '--target-w': bar.targetWidth,
                    '--bar-delay': `${bar.delayMs}ms`,
                  } as React.CSSProperties
                }
              >
                <span
                  className={`inline-flex items-center gap-1.5 whitespace-nowrap ${
                    bar.isTars
                      ? 'font-semibold text-[var(--color-text-primary)]'
                      : 'text-[var(--color-text-muted)]'
                  }`}
                >
                  {bar.isTars && (
                    <span
                      className="inline-block size-[5px] rotate-45 bg-[var(--color-accent-signal)]"
                      aria-hidden="true"
                    />
                  )}
                  {bar.label}
                </span>
                <div className="chart-track">
                  <div className="chart-bar" />
                </div>
                <span
                  className={`text-right tabular-nums ${
                    bar.isTars
                      ? 'font-semibold text-[var(--color-accent-signal)]'
                      : 'text-[var(--color-text-muted)]'
                  }`}
                >
                  {bar.valueLabel}
                </span>
              </div>
            ))}

            <div className="chart-ruler" aria-hidden="true">
              <span>0</span>
              <span>200</span>
              <span>400</span>
              <span>600</span>
              <span>800 MiB</span>
            </div>
          </div>

          <div className="flex flex-wrap justify-between gap-3 border-t border-[var(--color-border-inset)] pt-3 font-mono text-[10px] tracking-[0.04em] text-[var(--color-text-muted)]">
            <span>25.7 MiB standalone binary · 13.0 MiB bare</span>
            <span>ZERO NODE / PYTHON VM</span>
          </div>
        </article>

        {/* Chart 2: Cold-Start Latency P50 */}
        <article className="bench-panel">
          <span className="bench-corner bench-corner--tl" aria-hidden="true" />
          <span className="bench-corner bench-corner--tr" aria-hidden="true" />
          <span className="bench-corner bench-corner--bl" aria-hidden="true" />
          <span className="bench-corner bench-corner--br" aria-hidden="true" />

          <div className="flex items-end justify-between gap-4 border-b border-dashed border-[var(--color-border-inset)] pb-[18px]">
            <div>
              <div className="font-mono text-[10px] tracking-[0.1em] text-[var(--color-text-muted)] uppercase">
                FIG 02 · Cold-Start to 1st Request (P50)
              </div>
              <div className="mt-2 flex items-baseline gap-2">
                <span className="font-sans text-[clamp(40px,3.8vw,52px)] leading-[0.95] font-medium tracking-[-0.04em] text-[var(--color-text-primary)] tabular-nums">
                  {startupCount}
                </span>
                <span className="font-serif text-[24px] italic text-[var(--color-text-secondary)]">
                  ms
                </span>
              </div>
            </div>
            <div className="flex flex-col items-end gap-0.5 text-right">
              <span className="font-serif text-[28px] leading-none italic text-[var(--color-accent-signal)]">
                {'{2.9×}'}
              </span>
              <span className="font-mono text-[10px] tracking-[0.06em] text-[var(--color-text-muted)] uppercase">
                faster startup
              </span>
            </div>
          </div>

          <div className="flex flex-col gap-[11px]">
            {STARTUP_BARS.map((bar) => (
              <div
                key={bar.label}
                className={`chart-row ${bar.isTars ? 'chart-row--tars' : ''}`}
                style={
                  {
                    '--target-w': bar.targetWidth,
                    '--bar-delay': `${bar.delayMs}ms`,
                  } as React.CSSProperties
                }
              >
                <span
                  className={`inline-flex items-center gap-1.5 whitespace-nowrap ${
                    bar.isTars
                      ? 'font-semibold text-[var(--color-text-primary)]'
                      : 'text-[var(--color-text-muted)]'
                  }`}
                >
                  {bar.isTars && (
                    <span
                      className="inline-block size-[5px] rotate-45 bg-[var(--color-accent-signal)]"
                      aria-hidden="true"
                    />
                  )}
                  {bar.label}
                </span>
                <div className="chart-track">
                  <div className="chart-bar" />
                </div>
                <span
                  className={`text-right tabular-nums ${
                    bar.isTars
                      ? 'font-semibold text-[var(--color-accent-signal)]'
                      : 'text-[var(--color-text-muted)]'
                  }`}
                >
                  {bar.valueLabel}
                </span>
              </div>
            ))}

            <div className="chart-ruler" aria-hidden="true">
              <span>0</span>
              <span>600</span>
              <span>1200</span>
              <span>1800</span>
              <span>2400 ms</span>
            </div>
          </div>

          <div className="flex flex-wrap justify-between gap-3 border-t border-[var(--color-border-inset)] pt-3 font-mono text-[10px] tracking-[0.04em] text-[var(--color-text-muted)]">
            <span>8.3 ms bare launch · tools-enabled cold run</span>
            <span>LOOPBACK MOCK LLM</span>
          </div>
        </article>
      </div>

      {/* PART B: BRIDGE STATEMENT + BORDERLESS DEPLOYMENT REACH CARDS */}
      <div className="mb-6 flex flex-wrap items-end justify-between gap-6">
        <h3 className="max-w-[680px] text-[clamp(22px,2.2vw,28px)] leading-[1.3] font-medium tracking-[-0.025em]">
          When an agent runs in 13.7 MiB and wakes in milliseconds,{' '}
          <span className="text-[var(--color-text-secondary)]">
            it stops being just a terminal tool.
          </span>
        </h3>
        <span className="font-mono text-[11px] tracking-[0.06em] text-[var(--color-text-muted)]">
          03 DEPLOYMENT SURFACES
        </span>
      </div>

      <div
        ref={cardsRef}
        className={`ambition-grid grid grid-cols-1 gap-5 lg:grid-cols-3 ${cardsVisible ? 'is-visible' : ''}`}
      >
        {/* 001 Signal Orange Accent Card */}
        <article
          className="ambition-card ambition-card--accent"
          style={{ '--card-delay': '0ms' } as React.CSSProperties}
        >
          <div className="flex items-center justify-between">
            <h3 className="text-[21px] font-semibold tracking-[-0.022em]">
              Embedded in Agentic Apps
            </h3>
            <span className="font-mono text-[11px] tracking-[0.06em] opacity-65">001</span>
          </div>

          <div className="flex aspect-video w-full items-center justify-center">
            <svg viewBox="0 0 360 200" fill="none" className="size-full" aria-hidden="true">
              <g stroke="#1A1917" strokeWidth="1.2" opacity="0.65">
                <path d="M16 26V14H28" />
                <path d="M344 26V14H332" />
                <path d="M16 174V186H28" />
                <path d="M344 174V186H332" />
              </g>
              <g stroke="#1A1917" strokeWidth="1.35" fill="none">
                <circle cx="180" cy="100" r="72" />
                <circle cx="180" cy="114" r="58" />
                <circle cx="180" cy="128" r="44" />
                <circle cx="180" cy="144" r="28" />
                <circle cx="180" cy="154" r="12" fill="#1A1917" fillOpacity="0.12" />
              </g>
            </svg>
          </div>

          <div className="h-px bg-[rgba(26,25,23,0.16)]" />

          <div>
            <div className="font-mono text-[11.5px] font-bold tracking-[0.04em] text-[var(--color-ink-on-accent)]">
              tars -p --stream --json
            </div>
            <p className="mt-1 text-[13.5px] leading-[1.58] text-[rgba(26,25,23,0.86)]">
              Bundle directly inside IDEs, desktop copilots, and local workflows without shipping
              Node.js or Python.
            </p>
          </div>
        </article>

        {/* 002 Embedded Systems & Edge */}
        <article
          className="ambition-card"
          style={{ '--card-delay': '110ms' } as React.CSSProperties}
        >
          <div className="flex items-center justify-between">
            <h3 className="text-[21px] font-semibold tracking-[-0.022em]">
              Embedded Systems &amp; Edge
            </h3>
            <span className="font-mono text-[11px] tracking-[0.06em] opacity-65">002</span>
          </div>

          <div className="flex aspect-video w-full items-center justify-center">
            <svg viewBox="0 0 360 200" fill="none" className="size-full" aria-hidden="true">
              <g stroke="var(--color-diagram-stroke)" strokeWidth="1.2" opacity="0.45">
                <path d="M16 26V14H28" />
                <path d="M344 26V14H332" />
                <path d="M16 174V186H28" />
                <path d="M344 174V186H332" />
              </g>
              <g
                stroke="var(--color-diagram-stroke)"
                strokeWidth="1.3"
                strokeLinejoin="round"
                fill="none"
              >
                <polygon points="180,26 96,166 264,166" />
                <line x1="180" y1="26" x2="180" y2="142" />
                <polyline points="96,166 180,142 264,166" />
                <polyline points="113,138 180,118 247,138" />
                <polyline points="130,110 180,94 230,110" />
                <polyline points="147,82 180,70 213,82" />
                <polyline points="164,54 180,46 196,54" />
              </g>
            </svg>
          </div>

          <div className="h-px bg-[var(--color-border-inset)]" />

          <div>
            <div className="font-mono text-[11.5px] font-bold tracking-[0.04em] text-[var(--color-accent-signal)]">
              aarch64-linux · 8.3 ms bare
            </div>
            <p className="mt-1 text-[13.5px] leading-[1.58] text-[var(--color-text-secondary)]">
              Run autonomous edge agents on ARM64 Linux boards with offline SQLite WAL persistence
              and bwrap sandboxing.
            </p>
          </div>
        </article>

        {/* 003 Cloud Agent Clusters */}
        <article
          className="ambition-card"
          style={{ '--card-delay': '220ms' } as React.CSSProperties}
        >
          <div className="flex items-center justify-between">
            <h3 className="text-[21px] font-semibold tracking-[-0.022em]">Cloud Agent Clusters</h3>
            <span className="font-mono text-[11px] tracking-[0.06em] opacity-65">003</span>
          </div>

          <div className="flex aspect-video w-full items-center justify-center">
            <svg viewBox="0 0 360 200" fill="none" className="size-full" aria-hidden="true">
              <g stroke="var(--color-diagram-stroke)" strokeWidth="1.2" opacity="0.45">
                <path d="M16 26V14H28" />
                <path d="M344 26V14H332" />
                <path d="M16 174V186H28" />
                <path d="M344 174V186H332" />
              </g>
              <g stroke="var(--color-diagram-stroke)" strokeWidth="1.3" fill="none">
                <circle cx="180" cy="74" r="46" />
                <circle cx="146" cy="126" r="46" />
                <circle cx="214" cy="126" r="46" />
                <path
                  d="M170 105L190 98M168 112L192 104M170 118L190 111"
                  stroke="#F06428"
                  strokeWidth="1.7"
                />
              </g>
            </svg>
          </div>

          <div className="h-px bg-[var(--color-border-inset)]" />

          <div>
            <div className="font-mono text-[11.5px] font-bold tracking-[0.04em] text-[var(--color-accent-signal)]">
              14× denser pods · fail-closed
            </div>
            <p className="mt-1 text-[13.5px] leading-[1.58] text-[var(--color-text-secondary)]">
              Pack dramatically more concurrent sandboxed workers per host for CI pipelines, eval
              suites, and multi-agent fan-out.
            </p>
          </div>
        </article>
      </div>
    </section>
  );
}
