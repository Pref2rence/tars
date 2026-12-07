import * as React from 'react';

type SurfaceId = 'tui' | 'cli' | 'ecosystem';

interface SurfaceSpec {
  id: SurfaceId;
  tabLabel: string;
  tag: string;
  headline: string;
  summary: string;
  terminalLabel: string;
  terminalMode: string;
  commandLines: Array<{ prompt?: string; cmd: string; note?: string }>;
  highlights: Array<{ key: string; detail: string }>;
}

const SURFACES: SurfaceSpec[] = [
  {
    id: 'tui',
    tabLabel: 'Interactive TUI',
    tag: 'WORKFLOW · TERMINAL INTERFACE',
    headline: 'A responsive terminal workspace built for daily coding',
    summary:
      'Launch into a folder-trusted workspace, switch providers or models mid-session, inspect diffs, and rewind turns without leaving the keyboard.',
    terminalLabel: 'TARS TUI · v0.3.0',
    terminalMode: 'INTERACTIVE WORKSPACE',
    commandLines: [
      { prompt: '$', cmd: 'tars --workspace /path/repo', note: 'Trust prompt + new session' },
      { prompt: '$', cmd: 'tars -c', note: 'Continue most recent session' },
      { prompt: '$', cmd: 'tars -r', note: 'Open session picker (ID / prefix)' },
      {
        prompt: '>',
        cmd: '/provider   /model   @src/lib.rs   !! cargo test',
        note: 'In-TUI slash commands, file mentions & shell escape',
      },
      {
        prompt: '>',
        cmd: '/diff   /rewind   /repair   ?',
        note: 'Checkpoints, recovery & shortcut sheet',
      },
    ],
    highlights: [
      { key: '/provider & /model', detail: 'Configure presets and switch active models in place.' },
      { key: '@ & ! / !!', detail: 'Attach workspace files or run sandboxed/shell commands inline.' },
      { key: '/diff & /rewind', detail: 'Audit turn changes and revert to earlier checkpoints cleanly.' },
    ],
  },
  {
    id: 'cli',
    tabLabel: 'Headless CLI',
    tag: 'AUTOMATION · PIPELINES & CI',
    headline: 'Scriptable -p prompts, stdin piping, and structured JSON',
    summary:
      'Use the exact same native binary in CI jobs, git hooks, and shell pipelines with explicit environment credentials and deterministic subcommands.',
    terminalLabel: 'TARS CLI · HEADLESS',
    terminalMode: 'NON-INTERACTIVE / CI',
    commandLines: [
      {
        prompt: '$',
        cmd: 'tars -p --profile fast "Summarize this repository"',
        note: 'Single-shot prompt run',
      },
      {
        prompt: '$',
        cmd: 'git diff | tars -p --profile fast --stream "Review these changes"',
        note: 'Pipe stdin diffs directly into streaming output',
      },
      {
        prompt: '$',
        cmd: 'tars -p -c --api-key-env OPENAI_API_KEY "Follow up on the previous turn"',
        note: 'Continue session with explicit CI env auth',
      },
      {
        prompt: '$',
        cmd: 'tars doctor --json',
        note: 'Diagnostics for sandbox, tools & config',
      },
    ],
    highlights: [
      {
        key: 'Subcommands',
        detail: 'Built-in run, session, auth, mcp, trust, tools, doctor, and completions.',
      },
      {
        key: 'Explicit CI Auth',
        detail: 'Pass --api-key-env <VAR> or api_key_env in config.toml; never implicit.',
      },
      {
        key: 'Profile Overrides',
        detail: 'CLI flags override config.toml defaults cleanly for repeatable scripts.',
      },
    ],
  },
  {
    id: 'ecosystem',
    tabLabel: 'MCP & Sub-agents',
    tag: 'PROTOCOL · MULTI-PROVIDER & TOOLS',
    headline: 'Multi-protocol models, multimodal input, and scoped delegation',
    summary:
      'Connect OpenAI, Anthropic, or custom endpoints, attach images, wire MCP servers via mcp.json, and delegate to isolated sub-agents without silent downloads.',
    terminalLabel: 'TARS RUNTIME · PROTOCOLS',
    terminalMode: 'MCP / MULTIMODAL / SUB-AGENTS',
    commandLines: [
      { prompt: '$', cmd: 'tars auth set openai-responses', note: 'OpenAI / Anthropic / custom endpoints' },
      { prompt: '$', cmd: 'tars tools status && tars tools install rg', note: 'Explicit ripgrep >= 14 check' },
      { prompt: '>', cmd: '/mcp', note: 'Inspect servers declared in mcp.json' },
      { prompt: '>', cmd: '/agents', note: 'Manage scoped child sub-agents & convergence' },
    ],
    highlights: [
      {
        key: 'Multi-Protocol',
        detail: 'Supports OpenAI, Anthropic, custom endpoints, and multimodal image inputs.',
      },
      {
        key: 'MCP & Sub-agents',
        detail: 'Declarative mcp.json tools plus scoped sub-agents managed in TUI or CLI.',
      },
      {
        key: 'No Silent Downloads',
        detail: 'search_text uses external rg (>= 14) verified explicitly via tars tools.',
      },
    ],
  },
];

export default function SurfacesSection() {
  const [activeId, setActiveId] = React.useState<SurfaceId>('tui');
  const active = SURFACES.find((item) => item.id === activeId) ?? SURFACES[0];

  return (
    <section className="page-section" id="surfaces">
      <div className="section-rule">
        <span>◇ &nbsp; TWO SURFACES, ONE BINARY</span>
        <span className="section-rule-dots" aria-hidden="true" />
        <span>TUI · HEADLESS CLI · MCP</span>
      </div>

      <div className="mb-9 flex flex-wrap items-end justify-between gap-6">
        <h2 className="section-title">
          One binary. <span className="serif-accent text-[1.14em]">Interactive</span> or headless.
        </h2>

        <div
          role="tablist"
          aria-label="TARS execution surfaces"
          className="inline-flex flex-wrap gap-1.5 rounded-full bg-[var(--color-bg-surface)] p-1.5 shadow-[inset_0_0_0_1px_var(--color-border-inset)]"
        >
          {SURFACES.map((surface) => {
            const isSelected = surface.id === active.id;
            return (
              <button
                key={surface.id}
                type="button"
                role="tab"
                aria-selected={isSelected}
                onClick={() => setActiveId(surface.id)}
                className={`cursor-pointer rounded-full px-3.5 py-1.5 font-mono text-[11px] font-medium transition-all duration-180 ${
                  isSelected
                    ? 'bg-[var(--color-accent-signal)] text-[var(--color-ink-on-accent)]'
                    : 'text-[var(--color-text-secondary)] hover:text-[var(--color-text-primary)]'
                }`}
              >
                {surface.tabLabel}
              </button>
            );
          })}
        </div>
      </div>

      <div className="grid grid-cols-1 gap-5 lg:grid-cols-[1.2fr_0.8fr]">
        {/* Left: Warm Charcoal Terminal Stage */}
        <div className="stage-surface flex flex-col justify-between p-7" role="tabpanel">
          <div className="relative z-10 flex flex-col gap-5">
            <div className="flex flex-wrap items-center justify-between gap-3 border-b border-[rgba(239,234,224,0.08)] pb-3.5 font-mono text-[11px] text-[#a6a094]">
              <span className="inline-flex items-center gap-2">
                <span className="size-1.5 rounded-full bg-[#f06428]" aria-hidden="true" />
                {active.terminalLabel}
              </span>
              <span className="tracking-[0.06em] text-[#7a756b]">{active.terminalMode}</span>
            </div>

            <div className="flex flex-col gap-3">
              {active.commandLines.map((line) => (
                <div
                  key={line.cmd}
                  className="rounded-[12px] bg-[#232320] px-4 py-3 shadow-[inset_0_0_0_1px_rgba(239,234,224,0.08)]"
                >
                  <div className="flex items-start gap-2.5 font-mono text-[12.5px] leading-[1.55] text-[#efeae0]">
                    {line.prompt && (
                      <span className="select-none font-bold text-[#f06428]" aria-hidden="true">
                        {line.prompt}
                      </span>
                    )}
                    <code className="break-all text-[#efeae0]">{line.cmd}</code>
                  </div>
                  {line.note && (
                    <div className="mt-1 pl-5 font-mono text-[10.5px] text-[#a6a094]">
                      # {line.note}
                    </div>
                  )}
                </div>
              ))}
            </div>
          </div>

          <div className="relative z-10 mt-5 flex flex-wrap items-center justify-between gap-3 border-t border-[rgba(239,234,224,0.08)] pt-3.5 font-mono text-[10.5px] text-[#7a756b]">
            <span>{active.tag}</span>
            <span className="text-[#d2c8b5]">SINGLE NATIVE BINARY · CAUSA 0.3</span>
          </div>
        </div>

        {/* Right: Structured Spec Breakdown */}
        <div className="inset-card flex flex-col justify-between gap-6 p-7">
          <div>
            <div className="font-mono text-[10.5px] font-semibold tracking-[0.08em] text-[var(--color-accent-signal)] uppercase">
              {active.tabLabel}
            </div>
            <h3 className="mt-2 text-[24px] leading-[1.22] font-semibold tracking-[-0.025em]">
              {active.headline}
            </h3>
            <p className="mt-2.5 text-[14px] leading-[1.62] text-[var(--color-text-secondary)]">
              {active.summary}
            </p>
          </div>

          <div className="flex flex-col gap-3">
            {active.highlights.map((item) => (
              <div
                key={item.key}
                className="rounded-[12px] bg-[var(--color-bg-canvas)] px-4 py-3 shadow-[inset_0_0_0_1px_var(--color-border-inset)]"
              >
                <div className="font-mono text-[11.5px] font-semibold text-[var(--color-text-primary)]">
                  {item.key}
                </div>
                <p className="mt-1 text-[13px] leading-[1.55] text-[var(--color-text-secondary)]">
                  {item.detail}
                </p>
              </div>
            ))}
          </div>
        </div>
      </div>
    </section>
  );
}
