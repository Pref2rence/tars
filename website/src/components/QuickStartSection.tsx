import * as React from 'react';

type StackRowId = 'providers' | 'skills' | 'mcp';

interface StackRow {
  id: StackRowId;
  index: string;
  category: string;
  title: string;
  summary: string;
  fileLabel: string;
  badge: string;
  body: string;
  specs: { label: string; value: string }[];
  snippet: {
    line: string;
    tone?: 'comment' | 'key' | 'accent' | 'plain';
  }[];
  invariant: string;
}

const STACK_ROWS: StackRow[] = [
  {
    id: 'providers',
    index: '01',
    category: 'PROVIDERS & PROFILES',
    title: 'Any model, any endpoint',
    summary: 'OpenAI Responses, Anthropic, or local OpenAI-compatible servers',
    fileLabel: '~/.tars/config.toml',
    badge: 'PLAIN TOML · IMMUTABLE',
    body: 'Connect OpenAI Responses, Anthropic, or your own local/proxy OpenAI-compatible endpoint. Group models and reasoning efforts into named profiles and switch in place with /model or --profile.',
    specs: [
      { label: 'Config safety', value: 'Never auto-created or silently rewritten at startup' },
      { label: 'Session freeze', value: 'Reopened sessions keep their original definition' },
      { label: 'Credentials', value: 'Stored in 0600 host vault; CI opts in via --api-key-env' },
    ],
    snippet: [
      { line: 'version = 1', tone: 'plain' },
      { line: 'default_profile = "work"', tone: 'plain' },
      { line: '', tone: 'plain' },
      { line: '[profiles.work]', tone: 'accent' },
      { line: 'provider = "anthropic"', tone: 'key' },
      { line: 'model = "claude-sonnet-4"', tone: 'plain' },
      { line: 'reasoning_effort = "high"', tone: 'plain' },
      { line: 'credential = "work"              # 0600 host vault', tone: 'comment' },
      { line: '', tone: 'plain' },
      { line: '[profiles.local]', tone: 'accent' },
      { line: 'provider = "openai-chat"', tone: 'key' },
      { line: 'endpoint = "http://127.0.0.1:8080/v1/chat/completions"', tone: 'plain' },
      { line: 'model = "qwen3-coder-32b"', tone: 'plain' },
    ],
    invariant: 'Per-model limits & reasoning_efforts configurable per profile without guessing.',
  },
  {
    id: 'skills',
    index: '02',
    category: 'RULES, SKILLS & COMMANDS',
    title: 'Teach repo conventions without busting cache',
    summary: 'AGENTS.md, on-demand agentskills.io packages, and custom / commands',
    fileLabel: '<workspace_root>/.tars/',
    badge: 'CACHE-STABLE PRELUDE',
    body: 'TARS reads AGENTS.md / CLAUDE.md, loads agentskills.io skill packages on demand via load_skill, and registers project / commands from .tars/commands/*.md with zero shell execution.',
    specs: [
      { label: 'Two-region prelude', value: 'Static system prefix + dynamic user context block' },
      { label: 'Mid-turn updates', value: 'Appended as tail reminders so prompt cache stays hot' },
      { label: 'Custom commands', value: 'Expands $ARGUMENTS / $1..$9 safely; requires folder trust' },
    ],
    snippet: [
      { line: 'AGENTS.md                         # repo rules & boundaries', tone: 'accent' },
      { line: '.tars/', tone: 'key' },
      { line: '├── skills/', tone: 'plain' },
      { line: '│   └── rust-audit/SKILL.md       # loaded on demand via load_skill', tone: 'comment' },
      { line: '└── commands/', tone: 'plain' },
      { line: '    └── review.md                 # expands $ARGUMENTS · no shell', tone: 'comment' },
      { line: '', tone: 'plain' },
      { line: '# Two-region cache prelude', tone: 'comment' },
      { line: 'Role::System  → invariant instructions (frozen prefix)', tone: 'plain' },
      { line: 'Role::User    → AGENTS.md + <available_skills> + <env>', tone: 'plain' },
      { line: 'Mid-turn edit → appended as tail reminder (prefix stays hot)', tone: 'accent' },
    ],
    invariant: 'User skills (~/.tars/skills) and repo skills (.tars/skills) merge cleanly.',
  },
  {
    id: 'mcp',
    index: '03',
    category: 'TRUST-GATED MCP SERVERS',
    title: 'Extend tools over stdio or HTTP—never silently',
    summary: 'Opt-in per profile, ${VAR}-only secrets, and per-tool approval gates',
    fileLabel: '.tars/mcp.json',
    badge: 'STDIO & HTTP · EXPLICIT TRUST',
    body: 'Attach external MCP servers explicitly per profile (up to 8 per session, stdio or HTTP). Secret headers require ${VAR} placeholders, and repository .tars/mcp.json files never run until trusted.',
    specs: [
      { label: 'Secret hygiene', value: 'Expanded ${VAR} values never enter snapshots or logs' },
      { label: 'Tool approvals', value: 'Configure prompt, writes, or approve per server or tool' },
      { label: 'Workspace gate', value: 'Confirmed via TUI trust card or --trust-workspace-mcp' },
    ],
    snippet: [
      { line: '{', tone: 'plain' },
      { line: '  "mcpServers": {', tone: 'plain' },
      { line: '    "git": {', tone: 'accent' },
      { line: '      "command": "uvx",', tone: 'key' },
      { line: '      "args": ["mcp-server-git", "--repository", "."],', tone: 'plain' },
      { line: '      "approval": "prompt",', tone: 'plain' },
      { line: '      "tools": { "git_status": { "approval": "approve" } }', tone: 'comment' },
      { line: '    },', tone: 'plain' },
      { line: '    "docs": {', tone: 'accent' },
      { line: '      "type": "http",', tone: 'key' },
      { line: '      "url": "https://docs.internal/mcp",', tone: 'plain' },
      { line: '      "headers": { "Authorization": "Bearer ${DOCS_MCP_TOKEN}" }', tone: 'comment' },
      { line: '    }', tone: 'plain' },
      { line: '  }', tone: 'plain' },
      { line: '}', tone: 'plain' },
    ],
    invariant: 'Untrusted workspace .tars/mcp.json never spawns processes or expands secrets.',
  },
];

export default function QuickStartSection() {
  const [openId, setOpenId] = React.useState<StackRowId>('providers');

  return (
    <section className="page-section" id="ecosystem">
      <div className="section-rule">
        <span>◇ &nbsp; EXTENSIBILITY &amp; ECOSYSTEM</span>
        <span className="section-rule-dots" aria-hidden="true" />
        <span>PROVIDERS · SKILLS · MCP</span>
      </div>

      <div className="mb-10 flex flex-wrap items-end justify-between gap-6">
        <h2 className="section-title">
          Fits your stack, not the{' '}
          <span className="serif-accent text-[1.14em]">{'{other way}'}</span> around.
        </h2>
        <span className="font-mono text-[11px] tracking-[0.06em] text-[var(--color-text-muted)]">
          NO VENDOR LOCK-IN · PLAIN TEXT CONFIG
        </span>
      </div>

      {/* Layout B: Full-Width Editorial Accordion Index */}
      <div className="border-t border-[var(--color-border-default)]">
        {STACK_ROWS.map((row) => {
          const isOpen = row.id === openId;
          const panelId = `ecosystem-panel-${row.id}`;
          return (
            <div key={row.id} className="border-b border-[var(--color-border-default)]">
              <button
                type="button"
                aria-expanded={isOpen}
                aria-controls={panelId}
                onClick={() => setOpenId(row.id)}
                className="group flex w-full cursor-pointer items-center justify-between gap-4 py-6 text-left transition-colors duration-180"
              >
                <div className="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-5 gap-y-1.5">
                  <span
                    className={`w-7 shrink-0 font-mono text-[12px] font-semibold tracking-[0.08em] transition-colors ${
                      isOpen
                        ? 'text-[var(--color-accent-signal)]'
                        : 'text-[var(--color-text-muted)] group-hover:text-[var(--color-accent-signal)]'
                    }`}
                  >
                    {row.index}
                  </span>

                  <span
                    className={`text-[20px] leading-[1.25] font-semibold tracking-[-0.02em] transition-colors sm:text-[22px] ${
                      isOpen
                        ? 'text-[var(--color-text-primary)]'
                        : 'text-[var(--color-text-secondary)] group-hover:text-[var(--color-text-primary)]'
                    }`}
                  >
                    {row.title}
                  </span>

                  <span
                    className={`hidden text-[13.5px] text-[var(--color-text-muted)] transition-opacity duration-200 xl:inline ${
                      isOpen ? 'opacity-0' : 'opacity-100'
                    }`}
                    aria-hidden={isOpen}
                  >
                    — {row.summary}
                  </span>
                </div>

                <div className="flex shrink-0 items-center gap-4">
                  <span className="hidden font-mono text-[11px] text-[var(--color-text-muted)] sm:inline">
                    {row.fileLabel}
                  </span>
                  <span
                    className={`relative inline-flex h-7 w-7 items-center justify-center rounded-[6px] transition-colors duration-200 ${
                      isOpen
                        ? 'bg-[var(--color-bg-stage)] text-[#f06428]'
                        : 'text-[var(--color-text-muted)] shadow-[inset_0_0_0_1px_var(--color-border-inset)] group-hover:text-[var(--color-text-primary)]'
                    }`}
                    aria-hidden="true"
                  >
                    <span className="block h-[1.5px] w-2.5 bg-current" />
                    <span
                      className={`absolute block h-2.5 w-[1.5px] bg-current transition-transform duration-250 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none ${
                        isOpen ? 'scale-y-0 rotate-90' : 'scale-y-100 rotate-0'
                      }`}
                    />
                  </span>
                </div>
              </button>

              <div
                id={panelId}
                aria-hidden={!isOpen}
                className={`grid transition-[grid-template-rows,opacity] duration-320 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none ${
                  isOpen ? 'grid-rows-[1fr] opacity-100' : 'pointer-events-none grid-rows-[0fr] opacity-0'
                }`}
              >
                <div className="overflow-hidden">
                  <div
                    className={`grid grid-cols-1 items-start gap-8 pt-1 pb-8 pl-0 transition-transform duration-320 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none sm:pl-12 lg:grid-cols-[0.92fr_1.08fr] ${
                      isOpen ? 'translate-y-0' : '-translate-y-2'
                    }`}
                  >
                    {/* Left: Editorial Copy + Hairline Spec Facts */}
                    <div className="flex flex-col gap-6">
                      <div>
                        <div className="font-mono text-[10.5px] font-semibold tracking-[0.08em] text-[var(--color-accent-signal)]">
                          {row.category}
                        </div>
                        <p className="mt-2.5 text-[15px] leading-[1.65] text-[var(--color-text-secondary)]">
                          {row.body}
                        </p>
                      </div>

                      <dl className="divide-y divide-[var(--color-border-inset)] border-t border-b border-[var(--color-border-inset)]">
                        {row.specs.map((spec) => (
                          <div
                            key={spec.label}
                            className="grid grid-cols-[126px_minmax(0,1fr)] gap-3 py-3 text-[13px]"
                          >
                            <dt className="font-mono text-[11px] tracking-[0.04em] text-[var(--color-text-muted)]">
                              {spec.label}
                            </dt>
                            <dd className="text-[var(--color-text-primary)]">{spec.value}</dd>
                          </div>
                        ))}
                      </dl>
                    </div>

                    {/* Right: Warm Charcoal Real Config Preview */}
                    <div className="flex flex-col gap-2.5">
                      <div className="overflow-hidden rounded-[12px] bg-[var(--color-bg-stage)] text-[#efeae0] shadow-[inset_0_0_0_1px_var(--color-border-stage)]">
                        <div className="flex items-center justify-between gap-3 border-b border-[rgba(239,234,224,0.08)] px-4 py-2.5 font-mono text-[10.5px]">
                          <span className="text-[#d2c8b5]">{row.fileLabel}</span>
                          <span className="tracking-[0.06em] text-[#f06428]">{row.badge}</span>
                        </div>

                        <pre className="overflow-x-auto px-4 py-3.5 font-mono text-[11.5px] leading-[1.65]">
                          <code>
                            {row.snippet.map((entry, idx) => (
                              <span
                                key={`${row.id}-${idx}`}
                                className={`block ${
                                  entry.tone === 'accent'
                                    ? 'text-[#f06428]'
                                    : entry.tone === 'key'
                                      ? 'font-medium text-[#efeae0]'
                                      : entry.tone === 'comment'
                                        ? 'text-[#9e9482]'
                                        : 'text-[#d2c8b5]'
                                }`}
                              >
                                {entry.line || '\u00A0'}
                              </span>
                            ))}
                          </code>
                        </pre>
                      </div>

                      <p className="font-mono text-[11px] leading-[1.5] text-[var(--color-text-muted)]">
                        {row.invariant}
                      </p>
                    </div>
                  </div>
                </div>
              </div>
            </div>
          );
        })}
      </div>
    </section>
  );
}
