import type { CSSProperties } from 'react';
import { basePath } from '@/lib/shared';

// The same hue per actor as in the desk.
export const agentColors = {
  newsbot: '#3d8fe0',
  autopilot: '#2bb3b6',
  you: '#7c66ee',
  claude: '#8a93a6',
} as const;

export type AgentName = keyof typeof agentColors;

export function Logo({ size = 28, className }: { size?: number; className?: string }) {
  // eslint-disable-next-line @next/next/no-img-element
  return <img src={`${basePath}/logo.svg`} width={size} height={size} alt="" className={className} />;
}

export function Brand({ name }: { name: string }) {
  // "Ennead AI" is drawn as the word plus a purple pill; the accessible name stays whole.
  const word = name.replace(/\s*AI$/, '');
  return (
    <span className="flex items-center gap-2.5" aria-label={name}>
      <Logo size={26} />
      <b aria-hidden="true" className="flex items-center gap-[0.34em] text-[17px] font-bold leading-none tracking-[-0.03em]">
        {word}
        <span className="rounded-lg bg-[#9b87f5] px-[0.46em] pb-[0.22em] pt-[0.2em] text-[0.66em] tracking-normal text-[#17132f]">AI</span>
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
