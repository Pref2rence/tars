import * as React from 'react';
import { cva, type VariantProps } from 'class-variance-authority';
import { cn } from '@/lib/utils';

const badgeVariants = cva(
  'inline-flex items-center gap-1.5 rounded-full font-mono text-[10px] font-semibold tracking-[0.04em] transition-colors',
  {
    variants: {
      variant: {
        default:
          'bg-[var(--color-bg-pill)] text-[var(--color-text-primary)] px-2.5 py-0.5',
        outline:
          'border border-[var(--color-border-default)] text-[var(--color-text-muted)] rounded-[4px] px-1.5 py-0.5 font-normal',
        signal:
          'bg-[rgba(240,100,40,0.15)] text-[var(--color-accent-signal)] border border-[rgba(240,100,40,0.34)] px-2 py-0.5',
        solidSignal:
          'bg-[var(--color-accent-signal)] text-[var(--color-ink-on-accent)] px-2.5 py-0.5',
      },
    },
    defaultVariants: {
      variant: 'default',
    },
  },
);

export interface BadgeProps
  extends React.HTMLAttributes<HTMLSpanElement>,
    VariantProps<typeof badgeVariants> {}

function Badge({ className, variant, ...props }: BadgeProps) {
  return <span className={cn(badgeVariants({ variant }), className)} {...props} />;
}

export { Badge, badgeVariants };
