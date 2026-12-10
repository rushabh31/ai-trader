import type { CSSProperties } from 'react';

// The same hue per actor as in the desk.
export const agentColors = {
  newsbot: '#3d8fe0',
  autopilot: '#2bb3b6',
  you: '#7c66ee',
  claude: '#8a93a6',
} as const;

export type AgentName = keyof typeof agentColors;

/** The Nine mark: a 3x3 grid, six squares lit as three rising bars. Drawn inline so it follows the site theme;
 * the lit squares animate from global.css (.nine-on). */
export function Logo({ size = 28, className }: { size?: number; className?: string }) {
  const sq = (x: number, y: number) => <rect key={`${x}-${y}`} x={x} y={y} width="6" height="6" rx="1.5" />;
  return (
    <svg viewBox="1 1 22 22" width={size} height={size} aria-hidden="true" focusable="false" className={className}>
      <g className="fill-current opacity-20">{[[1, 1], [1, 9], [9, 1]].map(([x, y]) => sq(x, y))}</g>
      <g className="nine-on">{[[1, 17], [9, 9], [9, 17], [17, 1], [17, 9], [17, 17]].map(([x, y]) => sq(x, y))}</g>
    </svg>
  );
}

export function Brand({ name }: { name: string }) {
  // "Ennead AI" is drawn as the lowercase wordmark, "ai" lighter and indigo; the accessible name stays whole.
  const word = name.replace(/\s*AI$/, '').toLowerCase();
  return (
    <span className="flex items-baseline gap-2" aria-label={name}>
      <Logo size={13} className="self-baseline" />
      <b aria-hidden="true" className="text-[18px] font-semibold leading-none tracking-[-0.03em]">
        {word}
        <span className="ml-[0.22em] font-normal text-[#5148E0] dark:text-[#8F88FF]">ai</span>
      </b>
    </span>
  );
}

/** Inline actor colour chip for MDX: <Agent name="newsbot">News bot</Agent> */
export function Agent({ name, children }: { name: AgentName; children?: React.ReactNode }) {
  return (
    <span className="whitespace-nowrap">
      <span className="agent-dot" style={{ '--c': agentColors[name] } as CSSProperties} />
      {children ?? name}
    </span>
  );
}
