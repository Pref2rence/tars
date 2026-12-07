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

  return (
    <button
      type="button"
      onClick={toggle}
      className="header-btn"
      aria-label="Toggle Light and Dark theme"
    >
      {theme === 'light' ? (
        <Sun className="size-[15px] shrink-0" strokeWidth={1.8} aria-hidden="true" />
      ) : (
        <Moon className="size-[15px] shrink-0" strokeWidth={1.8} aria-hidden="true" />
      )}
      <span>{theme === 'light' ? 'Parchment' : 'Charcoal'}</span>
    </button>
  );
}
