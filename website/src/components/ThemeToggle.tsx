import * as React from 'react';
import { Moon, Sun } from 'lucide-react';

type Theme = 'light' | 'dark';

function readTheme(): Theme {
  if (typeof document === 'undefined') return 'light';
  return document.documentElement.getAttribute('data-theme') === 'dark' ? 'dark' : 'light';
}

export default function ThemeToggle() {
  const [theme, setTheme] = React.useState<Theme>('light');

  React.useEffect(() => {
    setTheme(readTheme());

    const onThemeChange = () => setTheme(readTheme());
    window.addEventListener('tars-theme-change', onThemeChange);
    return () => window.removeEventListener('tars-theme-change', onThemeChange);
  }, []);

  const toggle = () => {
    const next: Theme = theme === 'light' ? 'dark' : 'light';
    document.documentElement.setAttribute('data-theme', next);
    try {
      localStorage.setItem('tars-theme', next);
    } catch {
      // Ignore storage failures in restricted contexts
    }
    setTheme(next);
    window.dispatchEvent(new CustomEvent('tars-theme-change', { detail: next }));
  };

  const isLight = theme === 'light';

  return (
    <button
      type="button"
      onClick={toggle}
      className="header-btn h-[34px] w-[34px] justify-center !px-0"
      aria-label={isLight ? 'Switch to dark theme' : 'Switch to light theme'}
      title={isLight ? 'Switch to dark theme' : 'Switch to light theme'}
    >
      <span className="relative flex size-[16px] items-center justify-center">
        <Sun
          className={`absolute size-[15px] transition-all duration-300 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none ${
            isLight ? 'scale-100 rotate-0 opacity-100' : 'scale-50 rotate-90 opacity-0'
          }`}
          strokeWidth={1.8}
          aria-hidden="true"
        />
        <Moon
          className={`absolute size-[15px] transition-all duration-300 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none ${
            isLight ? 'scale-50 -rotate-90 opacity-0' : 'scale-100 rotate-0 opacity-100'
          }`}
          strokeWidth={1.8}
          aria-hidden="true"
        />
      </span>
    </button>
  );
}
