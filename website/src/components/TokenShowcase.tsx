import * as React from 'react';
import { ArrowRight, Check, Copy, RotateCcw, Terminal } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Badge } from '@/components/ui/badge';
import { tarsVersionLabel } from '@/lib/version';

interface SemanticToken {
  varName: string;
  light: string;
  dark: string;
  role: string;
}

const SEMANTIC_TOKENS: SemanticToken[] = [
  { varName: '--color-bg-canvas', light: '#EFEAE0', dark: '#1C1C1A', role: 'Page canvas' },
  { varName: '--color-bg-surface', light: '#F6F2EA', dark: '#242421', role: 'Card surface' },
  { varName: '--color-bg-stage', light: '#1C1C1A', dark: '#141412', role: 'Hero workbench' },
  { varName: '--color-border-default', light: '#D8D0C1', dark: '#34332E', role: 'Hairline border' },
  { varName: '--color-text-primary', light: '#1A1917', dark: '#EFEAE0', role: 'Primary ink' },
  { varName: '--color-text-secondary', light: '#5C5850', dark: '#A6A094', role: 'Body copy' },
  { varName: '--color-text-muted', light: '#827D73', dark: '#7A756B', role: 'Telemetry meta' },
  { varName: '--color-accent-signal', light: '#F06428', dark: '#F06428', role: 'Primary accent' },
  { varName: '--color-accent-deep', light: '#DE561C', dark: '#DE561C', role: 'Footer stub' },
  { varName: '--color-bg-cmd', light: '#1C1C1A', dark: '#D2C8B5', role: 'Primary CTA pill' },
];

type Theme = 'light' | 'dark';

function readTheme(): Theme {
  if (typeof document === 'undefined') return 'light';
  return document.documentElement.getAttribute('data-theme') === 'dark' ? 'dark' : 'light';
}

export default function TokenShowcase() {
  const [theme, setTheme] = React.useState<Theme>('light');
  const [toastMsg, setToastMsg] = React.useState<string | null>(null);
  const [copiedVar, setCopiedVar] = React.useState<string | null>(null);
  const timerRef = React.useRef<number | null>(null);

  React.useEffect(() => {
    setTheme(readTheme());

    const onThemeChange = () => setTheme(readTheme());
    window.addEventListener('tars-theme-change', onThemeChange);
    return () => {
      window.removeEventListener('tars-theme-change', onThemeChange);
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    };
  }, []);

  const copyToken = (token: SemanticToken) => {
    const val = theme === 'light' ? token.light : token.dark;
    const cssExpr = `var(${token.varName})`;
    navigator.clipboard?.writeText(cssExpr).catch(() => {});
    setCopiedVar(token.varName);
    setToastMsg(`Copied ${cssExpr} (${val})`);

    if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    timerRef.current = window.setTimeout(() => {
      setToastMsg(null);
      setCopiedVar(null);
    }, 1800);
  };

  return (
    <div className="flex flex-col gap-14">
      {/* 01 / Semantic Color Tokens */}
      <div>
        <div className="mb-[18px] font-mono text-[11px] tracking-[0.08em] text-[var(--color-text-muted)] uppercase">
          01 / Semantic Color Tokens (Click to copy CSS variable · Active:{' '}
          {theme === 'light' ? 'Warm Parchment' : 'Warm Charcoal'})
        </div>
        <div className="grid grid-cols-[repeat(auto-fill,minmax(220px,1fr))] gap-3.5">
          {SEMANTIC_TOKENS.map((token) => {
            const val = theme === 'light' ? token.light : token.dark;
            const isCopied = copiedVar === token.varName;
            return (
              <button
                key={token.varName}
                type="button"
                onClick={() => copyToken(token)}
                className="token-card text-left"
              >
                <div
                  className="mb-2.5 h-[54px] rounded-[8px] border border-[rgba(130,125,115,0.25)]"
                  style={{ background: `var(${token.varName})` }}
                />
                <div className="flex items-center justify-between gap-2">
                  <span className="font-mono text-[11.5px] font-semibold text-[var(--color-text-primary)]">
                    {token.varName}
                  </span>
                  {isCopied ? (
                    <Check className="size-3.5 shrink-0 text-[var(--color-accent-signal)]" />
                  ) : (
                    <Copy className="size-3 shrink-0 text-[var(--color-text-muted)] opacity-60" />
                  )}
                </div>
                <div className="mt-[3px] font-mono text-[10.5px] text-[var(--color-text-muted)]">
                  {val} · {token.role}
                </div>
              </button>
            );
          })}
        </div>
      </div>

      {/* 04 / shadcn/ui + TARS Component Primitives Preview */}
      <div>
        <div className="mb-[18px] font-mono text-[11px] tracking-[0.08em] text-[var(--color-text-muted)] uppercase">
          04 / shadcn/ui + TARS Component Primitives
        </div>

        <div className="grid grid-cols-1 gap-5 lg:grid-cols-2">
          {/* Buttons & Actions */}
          <div className="flex flex-col gap-5 rounded-[var(--radius-lg)] bg-[var(--color-bg-surface)] p-6 shadow-[inset_0_0_0_1px_var(--color-border-inset)]">
            <div className="font-mono text-[11px] tracking-[0.06em] text-[var(--color-text-muted)] uppercase">
              Buttons · shadcn/ui CVA + TARS Tokens
            </div>
            <div className="flex flex-wrap items-center gap-3">
              <Button variant="default" size="lg">
                <Terminal className="size-3.5" />
                <span>Primary Command</span>
                <ArrowRight className="size-3.5 text-[var(--color-cmd-arrow)]" />
              </Button>
              <Button variant="signal">Signal Accent</Button>
              <Button variant="outline">Header Outline</Button>
              <Button variant="surface" size="pill">
                <RotateCcw className="size-3" />
                <span>Replay</span>
              </Button>
              <Button variant="ghost" size="sm">
                Ghost Action
              </Button>
            </div>
          </div>

          {/* Badges & Status Pills */}
          <div className="flex flex-col gap-5 rounded-[var(--radius-lg)] bg-[var(--color-bg-surface)] p-6 shadow-[inset_0_0_0_1px_var(--color-border-inset)]">
            <div className="font-mono text-[11px] tracking-[0.06em] text-[var(--color-text-muted)] uppercase">
              Badges &amp; Telemetry Pills · Borderless / Inset Rule
            </div>
            <div className="flex flex-wrap items-center gap-2.5">
              <Badge variant="outline">{tarsVersionLabel}</Badge>
              <Badge variant="default">RUST 1.96+</Badge>
              <Badge variant="signal">rejected by sandbox</Badge>
              <Badge variant="solidSignal">14× LOWER RAM</Badge>
            </div>
            <p className="text-[13px] leading-[1.6] text-[var(--color-text-secondary)]">
              All TARS cards enforce the borderless / inset-translucent surface rule (
              <code className="rounded bg-[var(--color-bg-pill)] px-1.5 py-0.5 font-mono text-[11.5px]">
                box-shadow: inset 0 0 0 1px var(--color-border-inset)
              </code>
              ) — zero heavy outer borders.
            </p>
          </div>
        </div>
      </div>

      {/* Copy Toast */}
      <div role="status" aria-live="polite" className={`tars-toast ${toastMsg ? 'show' : ''}`}>
        {toastMsg ?? 'Copied to clipboard'}
      </div>
    </div>
  );
}
