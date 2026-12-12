import * as React from 'react';

interface BenchmarkBar {
  label: string;
  valueLabel: string;
  targetWidth: string;
  delayMs: number;
  isTars?: boolean;
}

const MEMORY_BARS: BenchmarkBar[] = [
  { label: 'TARS 0.3.2', valueLabel: '13.9 MiB', targetWidth: '3.5%', delayMs: 0, isTars: true },
  { label: 'Pi 1.8.0', valueLabel: '137.9 MiB', targetWidth: '34.5%', delayMs: 90 },
  { label: 'Claude Code', valueLabel: '210.4 MiB', targetWidth: '52.6%', delayMs: 180 },
  { label: 'DSH 0.2.3', valueLabel: '234.8 MiB', targetWidth: '58.7%', delayMs: 270 },
  { label: 'OpenCode 2.5', valueLabel: '342.4 MiB', targetWidth: '85.6%', delayMs: 360 },
];

const STARTUP_BARS: BenchmarkBar[] = [
  { label: 'TARS 0.3.2', valueLabel: '7.1 ms', targetWidth: '0.9%', delayMs: 45, isTars: true },
  { label: 'Claude Code', valueLabel: '202.1 ms', targetWidth: '25.3%', delayMs: 135 },
  { label: 'Pi 1.8.0', valueLabel: '218.9 ms', targetWidth: '27.4%', delayMs: 225 },
  { label: 'OpenCode 2.5', valueLabel: '476.8 ms', targetWidth: '59.6%', delayMs: 315 },
  { label: 'DSH 0.2.3', valueLabel: '665.1 ms', targetWidth: '83.1%', delayMs: 405 },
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

  const memCount = useCountUp(13.9, benchVisible, runKey);
  const startupCount = useCountUp(7.1, benchVisible, runKey);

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
          Small enough to embed.{' '}
          <span className="serif-accent text-[1.14em]">Fast</span> enough to disappear.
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
                {'{15×}'}
              </span>
              <span className="font-mono text-[10px] tracking-[0.06em] text-[var(--color-text-muted)] uppercase">
                lower RAM vs Claude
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
              <span>100</span>
              <span>200</span>
              <span>300</span>
              <span>400 MiB</span>
            </div>
          </div>

          <div className="flex flex-wrap justify-between gap-3 border-t border-[var(--color-border-inset)] pt-3 font-mono text-[10px] tracking-[0.04em] text-[var(--color-text-muted)]">
            <span>28.2 MiB standalone binary · 13.4 MiB bare</span>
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
                {'{28.5×}'}
              </span>
              <span className="font-mono text-[10px] tracking-[0.06em] text-[var(--color-text-muted)] uppercase">
                faster vs Claude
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
              <span>200</span>
              <span>400</span>
              <span>600</span>
              <span>800 ms</span>
            </div>
          </div>

          <div className="flex flex-wrap justify-between gap-3 border-t border-[var(--color-border-inset)] pt-3 font-mono text-[10px] tracking-[0.04em] text-[var(--color-text-muted)]">
            <span>6.8 ms bare launch · tools-enabled cold run</span>
            <span>LOOPBACK MOCK LLM</span>
          </div>
        </article>
      </div>

      {/* PART B: BRIDGE STATEMENT + BORDERLESS DEPLOYMENT REACH CARDS */}
      <div className="mb-6 flex flex-wrap items-end justify-between gap-6">
        <h3 className="max-w-[680px] text-[clamp(22px,2.2vw,28px)] leading-[1.3] font-medium tracking-[-0.025em]">
          When an agent runs in 13.9 MiB and wakes in 7.1 ms,{' '}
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
              Integrated in Agentic Apps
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
              {/* Host App Frame */}
              <rect
                x="44"
                y="28"
                width="272"
                height="144"
                rx="10"
                stroke="#1A1917"
                strokeWidth="1.25"
              />
              <line x1="44" y1="50" x2="316" y2="50" stroke="#1A1917" strokeWidth="1.1" opacity="0.6" />
              <circle cx="58" cy="39" r="2.2" fill="#1A1917" opacity="0.7" />
              <circle cx="67" cy="39" r="2.2" fill="#1A1917" opacity="0.45" />
              <circle cx="76" cy="39" r="2.2" fill="#1A1917" opacity="0.25" />

              {/* Left Sidebar Rail & Editor Lines */}
              <line x1="92" y1="50" x2="92" y2="172" stroke="#1A1917" strokeWidth="1.1" opacity="0.45" />
              <g stroke="#1A1917" strokeWidth="1.2" strokeLinecap="round" opacity="0.45">
                <line x1="56" y1="68" x2="78" y2="68" />
                <line x1="56" y1="80" x2="74" y2="80" />
                <line x1="56" y1="92" x2="80" y2="92" />
                <line x1="56" y1="104" x2="70" y2="104" />
              </g>
              <g stroke="#1A1917" strokeWidth="1.25" strokeLinecap="round" opacity="0.7">
                <line x1="105" y1="70" x2="144" y2="70" />
                <line x1="105" y1="83" x2="152" y2="83" />
                <line x1="113" y1="96" x2="148" y2="96" />
                <line x1="113" y1="126" x2="150" y2="126" />
                <line x1="105" y1="139" x2="138" y2="139" />
                <line x1="105" y1="152" x2="146" y2="152" />
              </g>

              {/* Bidirectional Stream Arrows */}
              <g stroke="#1A1917" strokeWidth="1.15">
                <line x1="156" y1="102" x2="179" y2="102" strokeDasharray="3 3" />
                <polyline points="174,99 179,102 174,105" fill="none" strokeLinecap="round" strokeLinejoin="round" />
                <circle cx="156" cy="102" r="1.8" fill="#1A1917" />

                <line x1="157" y1="118" x2="180" y2="118" strokeDasharray="3 3" />
                <polyline points="162,115 157,118 162,121" fill="none" strokeLinecap="round" strokeLinejoin="round" />
                <circle cx="180" cy="118" r="1.8" fill="#1A1917" />
              </g>

              {/* Embedded TARS Module */}
              <rect
                x="182"
                y="64"
                width="118"
                height="92"
                rx="8"
                fill="#1A1917"
                fillOpacity="0.08"
                stroke="#1A1917"
                strokeWidth="1.3"
              />
              <polygon points="200,76 206,82 200,88 194,82" fill="#1A1917" />
              <text
                x="213"
                y="85.5"
                fill="#1A1917"
                fontFamily="var(--font-mono)"
                fontSize="9.5"
                fontWeight="700"
                letterSpacing="0.08em"
              >
                TARS
              </text>
              <line x1="194" y1="98" x2="288" y2="98" stroke="#1A1917" strokeWidth="1" opacity="0.35" />

              <rect x="194" y="109" width="94" height="16" rx="4" fill="#1A1917" fillOpacity="0.07" />
              <circle cx="203" cy="117" r="2" fill="#1A1917" />
              <text
                x="211"
                y="120"
                fill="#1A1917"
                fontFamily="var(--font-mono)"
                fontSize="8.5"
                fontWeight="600"
              >
                13.9 MiB
              </text>

              <rect x="194" y="131" width="94" height="16" rx="4" fill="#1A1917" fillOpacity="0.07" />
              <circle cx="203" cy="139" r="2" fill="#1A1917" opacity="0.65" />
              <text
                x="211"
                y="142"
                fill="#1A1917"
                fontFamily="var(--font-mono)"
                fontSize="8.5"
                fontWeight="600"
              >
                stdio json
              </text>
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

              {/* Blueprint Callout & Leader Line */}
              <g opacity="0.72">
                <text
                  x="44"
                  y="54"
                  fill="var(--color-diagram-stroke)"
                  fontFamily="var(--font-mono)"
                  fontSize="8.5"
                  fontWeight="600"
                  letterSpacing="0.06em"
                >
                  ARM64 · 13 MiB
                </text>
                <polyline
                  points="44,60 120,60 165,103"
                  stroke="var(--color-diagram-stroke)"
                  strokeWidth="1"
                  strokeDasharray="2.5 2.5"
                  opacity="0.55"
                />
              </g>

              {/* Optical Scan Cone & Target Crosshair */}
              <g stroke="#F06428">
                <line
                  x1="217"
                  y1="56"
                  x2="274"
                  y2="152"
                  strokeWidth="1.1"
                  strokeDasharray="3 3"
                  opacity="0.55"
                />
                <line
                  x1="217"
                  y1="55"
                  x2="294"
                  y2="152"
                  strokeWidth="1.1"
                  strokeDasharray="3 3"
                  opacity="0.45"
                />
                <circle cx="284" cy="152" r="5" strokeWidth="1.1" opacity="0.75" />
                <line x1="276" y1="152" x2="292" y2="152" strokeWidth="1" opacity="0.7" />
                <line x1="284" y1="145" x2="284" y2="159" strokeWidth="1" opacity="0.7" />
              </g>

              {/* Terrain Ground Line */}
              <path
                d="M44 156 L108 156 L118 153 L148 156 L248 156 L264 152 L316 156"
                stroke="var(--color-diagram-stroke)"
                strokeWidth="1.2"
                strokeLinecap="round"
                opacity="0.55"
              />
              <g stroke="var(--color-diagram-stroke)" strokeWidth="1" opacity="0.35">
                <line x1="62" y1="160" x2="72" y2="160" />
                <line x1="198" y1="160" x2="210" y2="160" />
                <line x1="296" y1="160" x2="306" y2="160" />
              </g>

              {/* Rocker-Bogie Suspension Linkage */}
              <g
                stroke="var(--color-diagram-stroke)"
                strokeWidth="1.25"
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <line x1="154" y1="120" x2="144" y2="134" />
                <line x1="144" y1="134" x2="126" y2="144" />
                <line x1="144" y1="134" x2="176" y2="144" />
                <line x1="144" y1="134" x2="196" y2="120" opacity="0.65" />
                <line x1="196" y1="120" x2="230" y2="144" />
                <circle cx="154" cy="120" r="2" fill="var(--color-diagram-stroke)" stroke="none" />
                <circle cx="196" cy="120" r="2" fill="var(--color-diagram-stroke)" stroke="none" />
              </g>

              {/* Rear Parabolic High-Gain Dish */}
              <g stroke="var(--color-diagram-stroke)" strokeWidth="1.2" strokeLinecap="round">
                <line x1="136" y1="94" x2="136" y2="76" />
                <path d="M125 69 Q136 80 147 69" />
                <circle cx="136" cy="67" r="1.6" fill="var(--color-diagram-stroke)" stroke="none" />
              </g>

              {/* Rear Angled RTG Power Fin */}
              <polygon
                points="100,101 120,97 118,113 96,115"
                stroke="var(--color-diagram-stroke)"
                strokeWidth="1.15"
                strokeLinejoin="round"
              />
              <line x1="103" y1="106" x2="115" y2="104" stroke="var(--color-diagram-stroke)" strokeWidth="1" opacity="0.55" />
              <line x1="101" y1="110" x2="114" y2="108" stroke="var(--color-diagram-stroke)" strokeWidth="1" opacity="0.55" />

              {/* Chamfered Rover Chassis */}
              <polygon
                points="122,94 216,94 228,104 224,120 124,120 118,106"
                fill="var(--color-diagram-stroke)"
                fillOpacity="0.05"
                stroke="var(--color-diagram-stroke)"
                strokeWidth="1.3"
                strokeLinejoin="round"
              />

              {/* Active Compute Core Inside Chassis */}
              <polygon
                points="174,100 181,107 174,114 167,107"
                fill="#F06428"
                fillOpacity="0.2"
                stroke="#F06428"
                strokeWidth="1.25"
              />
              <circle cx="174" cy="107" r="2" fill="#F06428" />

              {/* Front Mast & Optical Camera Head */}
              <line
                x1="206"
                y1="94"
                x2="206"
                y2="61"
                stroke="var(--color-diagram-stroke)"
                strokeWidth="1.3"
              />
              <rect
                x="196"
                y="48"
                width="24"
                height="13"
                rx="3"
                fill="var(--color-diagram-stroke)"
                fillOpacity="0.06"
                stroke="var(--color-diagram-stroke)"
                strokeWidth="1.25"
              />
              <line x1="201" y1="54.5" x2="208" y2="54.5" stroke="var(--color-diagram-stroke)" strokeWidth="1.1" opacity="0.55" />
              <circle cx="215" cy="54.5" r="2.2" fill="#F06428" />

              {/* 3 Side-Profile Wheels */}
              {[126, 176, 230].map((cx) => (
                <g key={cx}>
                  <circle
                    cx={cx}
                    cy={144}
                    r="12"
                    fill="var(--color-bg-surface)"
                    stroke="var(--color-diagram-stroke)"
                    strokeWidth="1.3"
                  />
                  <circle
                    cx={cx}
                    cy={144}
                    r="4.5"
                    stroke="var(--color-diagram-stroke)"
                    strokeWidth="1.1"
                    opacity="0.7"
                  />
                  <circle cx={cx} cy={144} r="1.5" fill="var(--color-diagram-stroke)" />
                </g>
              ))}
            </svg>
          </div>

          <div className="h-px bg-[var(--color-border-inset)]" />

          <div>
            <div className="font-mono text-[11.5px] font-bold tracking-[0.04em] text-[var(--color-accent-signal)]">
              aarch64-linux · 6.8 ms bare
            </div>
            <p className="mt-1 text-[13.5px] leading-[1.58] text-[var(--color-text-secondary)]">
              Run a single native ARM64 binary on constrained edge boards—leaving scarce memory and
              CPU for the workloads that matter.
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

              {/* Top Orchestrator Bus & Fan-Out Drop Lines */}
              <g stroke="var(--color-diagram-stroke)" strokeWidth="1.2">
                <line x1="60" y1="38" x2="300" y2="38" opacity="0.7" />
                <line x1="84" y1="38" x2="84" y2="54" opacity="0.6" />
                <line x1="132" y1="38" x2="132" y2="54" opacity="0.6" />
                <line x1="180" y1="38" x2="180" y2="54" stroke="#F06428" />
                <line x1="228" y1="38" x2="228" y2="54" opacity="0.6" />
                <line x1="276" y1="38" x2="276" y2="54" opacity="0.6" />
              </g>
              <polygon points="180,31 187,38 180,45 173,38" fill="#F06428" />
              <circle cx="84" cy="38" r="2" fill="var(--color-diagram-stroke)" />
              <circle cx="132" cy="38" r="2" fill="var(--color-diagram-stroke)" />
              <circle cx="228" cy="38" r="2" fill="var(--color-diagram-stroke)" />
              <circle cx="276" cy="38" r="2" fill="var(--color-diagram-stroke)" />

              {/* Host Rack Perimeter */}
              <rect
                x="52"
                y="54"
                width="256"
                height="114"
                rx="10"
                stroke="var(--color-diagram-stroke)"
                strokeWidth="1.3"
              />

              {/* 5x3 Sandboxed Micro-Pod Grid */}
              {[69, 100, 131].map((rowY, rowIdx) =>
                [65, 113, 161, 209, 257].map((colX, colIdx) => {
                  const isActive =
                    (rowIdx === 0 && (colIdx === 0 || colIdx === 2)) ||
                    (rowIdx === 1 && colIdx === 1) ||
                    (rowIdx === 2 && colIdx === 3);

                  return (
                    <g key={`${rowIdx}-${colIdx}`}>
                      <rect
                        x={colX}
                        y={rowY}
                        width="38"
                        height="22"
                        rx="4"
                        fill={isActive ? '#F06428' : 'none'}
                        fillOpacity={isActive ? 0.14 : undefined}
                        stroke={isActive ? '#F06428' : 'var(--color-diagram-stroke)'}
                        strokeWidth={isActive ? '1.3' : '1.1'}
                        opacity={isActive ? 1 : 0.6}
                      />
                      <circle
                        cx={colX + 8}
                        cy={rowY + 11}
                        r="2"
                        fill={isActive ? '#F06428' : 'var(--color-diagram-stroke)'}
                        opacity={isActive ? 1 : 0.45}
                      />
                      <line
                        x1={colX + 14}
                        y1={rowY + 11}
                        x2={colX + 31}
                        y2={rowY + 11}
                        stroke={isActive ? '#F06428' : 'var(--color-diagram-stroke)'}
                        strokeWidth="1.3"
                        strokeLinecap="round"
                        opacity={isActive ? 0.9 : 0.4}
                      />
                    </g>
                  );
                }),
              )}
            </svg>
          </div>

          <div className="h-px bg-[var(--color-border-inset)]" />

          <div>
            <div className="font-mono text-[11.5px] font-bold tracking-[0.04em] text-[var(--color-accent-signal)]">
              15× denser pods · fail-closed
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
