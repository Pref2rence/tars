import * as React from 'react';
import { cva, type VariantProps } from 'class-variance-authority';
import { cn } from '@/lib/utils';

const buttonVariants = cva(
  'inline-flex items-center justify-center gap-2 whitespace-nowrap rounded-[var(--radius-sm)] font-mono text-[11.5px] font-medium transition-all duration-180 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--ring)] focus-visible:ring-offset-1 disabled:pointer-events-none disabled:opacity-50 cursor-pointer [&_svg]:pointer-events-none [&_svg]:size-3.5 [&_svg]:shrink-0',
  {
    variants: {
      variant: {
        default:
          'bg-[var(--primary)] text-[var(--primary-foreground)] hover:-translate-y-px',
        signal:
          'bg-[var(--color-accent-signal)] text-[var(--color-ink-on-accent)] hover:bg-[var(--color-accent-deep)] hover:-translate-y-px',
        surface:
          'bg-[var(--color-bg-surface)] text-[var(--color-text-primary)] shadow-[inset_0_0_0_1px_var(--color-border-inset)] hover:text-[var(--color-accent-signal)] hover:-translate-y-px',
        outline:
          'border border-[var(--color-border-default)] bg-[var(--color-bg-surface)] text-[var(--color-text-primary)] hover:border-[var(--color-accent-signal)] hover:-translate-y-px',
        ghost:
          'bg-transparent text-[var(--color-text-secondary)] hover:bg-[var(--color-bg-pill)] hover:text-[var(--color-text-primary)]',
      },
      size: {
        default: 'h-[34px] px-3',
        sm: 'h-7 px-2.5 text-[10.5px]',
        lg: 'h-11 rounded-[var(--radius-md)] px-[18px] text-[12px]',
        pill: 'h-7 rounded-full px-3 text-[10.5px]',
        icon: 'size-[34px]',
      },
    },
    defaultVariants: {
      variant: 'default',
      size: 'default',
    },
  },
);

export interface ButtonProps
  extends React.ButtonHTMLAttributes<HTMLButtonElement>,
    VariantProps<typeof buttonVariants> {}

const Button = React.forwardRef<HTMLButtonElement, ButtonProps>(
  ({ className, variant, size, ...props }, ref) => {
    return (
      <button
        ref={ref}
        className={cn(buttonVariants({ variant, size, className }))}
        {...props}
      />
    );
  },
);
Button.displayName = 'Button';

export { Button, buttonVariants };
