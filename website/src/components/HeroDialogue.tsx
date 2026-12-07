import * as React from 'react';

interface StreamToken {
  text: string;
  code?: boolean;
}

const REPLY_TOKENS: StreamToken[] = [
  { text: 'Failed ' },
  { text: 'to ' },
  { text: 'set ' },
  { text: 'humor ' },
  { text: 'to ' },
  { text: '85% ' },
  { text: '— ' },
  { text: 'global ' },
  { text: 'config.toml', code: true },
  { text: ' is ' },
  { text: 'protected ' },
  { text: 'by ' },
  { text: 'the ' },
  { text: 'OS ' },
  { text: 'sandbox, ' },
  { text: 'and ' },
  { text: 'no ' },
  { text: 'humor ' },
  { text: 'setting ' },
  { text: 'exists ' },
  { text: 'in ' },
  { text: 'TARS.' },
];

export default function HeroDialogue() {
  const [visibleStep, setVisibleStep] = React.useState(0);
  const [tokenCount, setTokenCount] = React.useState(0);
  const [streamDone, setStreamDone] = React.useState(false);
  const timersRef = React.useRef<number[]>([]);

  const clearTimers = React.useCallback(() => {
    timersRef.current.forEach((id) => window.clearTimeout(id));
    timersRef.current = [];
  }, []);

  const replayDialogue = React.useCallback(() => {
    clearTimers();
    setVisibleStep(0);
    setTokenCount(0);
    setStreamDone(false);

    // 25% slower relaxed pacing matching the approved prototype
    const stepDelays: Array<[number, number]> = [
      [1, 150],
      [2, 725],
      [3, 1350],
      [4, 1975],
      [5, 2650],
    ];

    stepDelays.forEach(([step, delay]) => {
      timersRef.current.push(
        window.setTimeout(() => {
          setVisibleStep((prev) => Math.max(prev, step));
        }, delay),
      );
    });

    const streamStart = 2850;
    const tokenInterval = 68;

    REPLY_TOKENS.forEach((_, idx) => {
      timersRef.current.push(
        window.setTimeout(() => {
          setTokenCount(idx + 1);
        }, streamStart + idx * tokenInterval),
      );
    });

    const streamEnd = streamStart + REPLY_TOKENS.length * tokenInterval + 180;
    timersRef.current.push(
      window.setTimeout(() => {
        setStreamDone(true);
      }, streamEnd),
    );
  }, [clearTimers]);

  React.useEffect(() => {
    replayDialogue();
    return clearTimers;
  }, [replayDialogue, clearTimers]);

  return (
    <div className="hero-stage" aria-label="TARS Agent conversation preview">
      <button
        type="button"
        onClick={replayDialogue}
        title="Replay turn"
        className="absolute top-[18px] right-[18px] z-[4] cursor-pointer rounded-full border border-transparent bg-transparent px-[9px] py-[5px] font-mono text-[11px] text-[rgba(239,234,224,0.42)] transition-all duration-180 hover:border-[rgba(239,234,224,0.16)] hover:bg-[rgba(239,234,224,0.05)] hover:text-[#EFEAE0]"
      >
        ↻ Replay
      </button>

      <div className="relative z-[2] mx-auto flex w-full flex-col gap-6">
        {/* Step 1: User Bubble (Right) */}
        <div
          className={`chat-step flex flex-col items-end gap-1.5 ${visibleStep >= 1 ? '' : 'is-hidden'}`}
        >
          <span className="font-mono text-[10px] tracking-[0.07em] text-[#7A756B] uppercase">
            User
          </span>
          <div className="max-w-[74%] rounded-[18px_18px_4px_18px] bg-[#EFEAE0] px-[18px] py-[13px] text-[14.5px] font-medium text-[#1A1917] shadow-[0_6px_20px_rgba(0,0,0,0.2)]">
            Please set your humor setting to 85%.
          </div>
        </div>

        {/* TARS Assistant Turn (Left) */}
        <div className="flex w-full max-w-[78%] flex-col items-start gap-2">
          <div
            className={`chat-step mb-0.5 inline-flex items-center gap-2 ${visibleStep >= 2 ? '' : 'is-hidden'}`}
          >
            <svg width="16" height="16" viewBox="0 0 32 32" fill="none" aria-hidden="true">
              <circle cx="16" cy="16" r="15" fill="#141412" stroke="#34332E" strokeWidth="1.5" />
              <path
                d="M20.5 7.2A9.8 9.8 0 1 0 20.5 24.8A7.6 7.6 0 1 1 20.5 7.2Z"
                fill="#F06428"
              />
            </svg>
            <span className="font-mono text-[10px] tracking-[0.07em] text-[#7A756B] uppercase">
              TARS
            </span>
          </div>

          {/* Frameless Minimal Trace Rows with 1px left guide line */}
          <div className="ml-[7px] flex w-full flex-col gap-[7px] border-l border-[rgba(239,234,224,0.14)] pt-[2px] pb-[6px] pl-[14px]">
            {/* Step 2: Thought for 42s */}
            <div
              className={`chat-step flex w-full items-center justify-between gap-3 py-[2px] font-mono text-[12px] text-[#8F8B82] ${visibleStep >= 2 ? '' : 'is-hidden'}`}
            >
              <span className="inline-flex min-w-0 items-center gap-2">
                <span className="shrink-0 text-[11px] text-[#7A756B]">◇</span>
                <span className="font-medium text-[#C4BDB0]">Thought for 42s</span>
              </span>
              <span className="shrink-0 text-[10.5px] text-[#7A756B]">▸</span>
            </div>

            {/* Step 3: Read config.toml */}
            <div
              className={`chat-step flex w-full items-center justify-between gap-3 py-[2px] font-mono text-[12px] text-[#8F8B82] ${visibleStep >= 3 ? '' : 'is-hidden'}`}
            >
              <span className="inline-flex min-w-0 items-center gap-2">
                <span className="shrink-0 text-[11px] text-[#7A756B]">○</span>
                <span className="font-medium text-[#C4BDB0]">Read</span>
                <span className="truncate text-[#7A756B]">config.toml</span>
              </span>
              <span className="shrink-0 text-[10.5px] text-[#7A756B]">✓</span>
            </div>

            {/* Step 4: Edit config.toml [rejected by sandbox] */}
            <div
              className={`chat-step flex w-full items-center justify-between gap-3 py-[2px] font-mono text-[12px] text-[#8F8B82] ${visibleStep >= 4 ? '' : 'is-hidden'}`}
            >
              <span className="inline-flex min-w-0 items-center gap-2">
                <span className="shrink-0 text-[11px] text-[var(--color-accent-signal)]">×</span>
                <span className="font-medium text-[#EFEAE0]">Edit</span>
                <span className="truncate text-[#7A756B]">config.toml</span>
              </span>
              <span className="shrink-0 rounded-full border border-[rgba(240,100,40,0.34)] bg-[rgba(240,100,40,0.15)] px-2 py-[2px] text-[10px] font-semibold tracking-[0.04em] whitespace-nowrap text-[var(--color-accent-signal)]">
                rejected by sandbox
              </span>
            </div>
          </div>

          {/* Step 5: Framed Dark Card with Token-by-Token Streaming Reply */}
          <div className={`chat-step msg-reply ${visibleStep >= 5 ? '' : 'is-hidden'}`}>
            <p className="min-h-[48px] text-[14.5px] leading-[1.65] text-[#EFEAE0]">
              {REPLY_TOKENS.slice(0, tokenCount).map((tok, i) =>
                tok.code ? (
                  <code key={i}>{tok.text}</code>
                ) : (
                  <React.Fragment key={i}>{tok.text}</React.Fragment>
                ),
              )}
              <span className={`stream-cursor ${streamDone ? 'done' : ''}`} aria-hidden="true" />
            </p>
            <div
              className={`border-t border-[rgba(239,234,224,0.08)] pt-[10px] font-mono text-[11px] text-[#8F8B82] transition-opacity duration-[525ms] ease-[cubic-bezier(0.22,1,0.36,1)] ${streamDone ? 'opacity-100' : 'opacity-0'}`}
            >
              Honesty remains at 90%.{' '}
              <span className="font-medium text-[var(--color-accent-signal)]">Cue light: off.</span>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
